// 图形化编辑 ~/.nova/alkaid/config.jsonc。只接管界面上的字段，其余键（npm、variants、
// modalities.output 等）经 raw 原样写回；options 中除 baseURL/apiKey/headers 外
// 的键都作为「自定义字段」展示（采样参数、厂商字段等），由后端透传或消费。
// Lyra 跟随系统代理：旧配置里的 options.proxy 不展示，保存时丢弃。

export type Kv = { key: string; value: string };
export type ContextRuleDraft = { keyword: string; context: string };
export type ModelDraft = {
  id: string;
  name: string;
  reasoning: boolean;
  image: boolean;
  context: string;
  output: string;
  headers: Kv[];
  fields: Kv[];
  raw: Record<string, any>;
};
export type ProviderDraft = {
  id: string;
  /** 自适应预设（见后端 lyra/presets.rs），为空表示手动配置。 */
  preset: string;
  name: string;
  api: string;
  baseURL: string;
  apiKey: string;
  /** 绕过系统代理直连并自动优选就近边缘 IP；缺省关闭。 */
  autoRoute: boolean;
  /** AGY ACP 独立本机账号及连接选项，不是 HTTP 请求字段。 */
  agyAccount: string;
  agyProxyMode: AgyProxyMode;
  agyProxy: string;
  agyBinary: string;
  /** 模型关键词过滤（逗号分隔），空表示不过滤。 */
  modelFilter: string;
  contextRules: ContextRuleDraft[];
  headers: Kv[];
  fields: Kv[];
  models: ModelDraft[];
  raw: Record<string, any>;
};

export const APIS = ["openai-completions", "openai-responses", "anthropic-messages"];
/** 后端 lyra/presets.rs 的自适应预设：只填 Key 即自动拉取模型列表；baseURL 为空表示需自填。 */
export type Preset = { id: string; name: string; baseURL: string; local?: boolean };
export const isLocalPreset = (id: string) => id === "local-codex" || id === "local-claude-code" || id === "server-support" || id === "codebuddy" || id === "agy-acp";
const RETIRED_PROVIDERS = new Set(["antigravity", "devin"]);
const isRetiredProvider = (raw: Record<string, any>) =>
  (typeof raw.preset === "string" && RETIRED_PROVIDERS.has(raw.preset)) ||
  (typeof raw.api === "string" && RETIRED_PROVIDERS.has(raw.api));
export type AgyProxyMode = "system" | "direct" | "manual";
const AGY_OPTIONS = ["agyAccount", "agyProxyMode", "agyProxy", "agyBinary"];
const OPTION_KEYS = ["baseURL", "baseUrl", "apiKey", "autoRoute", "proxy", "headers", ...AGY_OPTIONS];
export const isAgyProvider = (p: { preset?: string; api?: string }) => p.preset === "agy-acp" || p.api === "agy-acp";
export type AgyProviderOptions = { agyAccount: string; agyProxyMode?: AgyProxyMode; agyProxy?: string; agyBinary?: string };
export const agyProviderOptions = (p: ProviderDraft): AgyProviderOptions => ({
  agyAccount: p.agyAccount.trim(),
  // Keep the exact legacy direct/manual representation on incidental saves.
  ...(p.agyProxyMode === "system" || p.raw.options?.agyProxyMode !== undefined ? { agyProxyMode: p.agyProxyMode } : {}),
  ...(p.agyProxyMode === "manual" && p.agyProxy.trim() ? { agyProxy: p.agyProxy.trim() } : {}),
  ...(p.agyBinary.trim() ? { agyBinary: p.agyBinary.trim() } : {}),
});
export function validateAgyOptions(p: ProviderDraft): string | null {
  const o = agyProviderOptions(p);
  if (!o.agyAccount) return "请选择反重力 CLI 已保存的账号";
  if (!/^[A-Za-z0-9_-]{1,64}$/.test(o.agyAccount)) return "AGY ACP 账号标识无效";
  if (o.agyBinary && /[\0\r\n]|:\/\//.test(o.agyBinary)) return "AGY ACP CLI 路径无效";
  if (p.agyProxyMode === "manual" && !o.agyProxy) return "请输入手动代理地址";
  if (o.agyProxy) {
    try {
      const u = new URL(o.agyProxy);
      if (/[\u0000-\u0020]/.test(o.agyProxy) || !["http:", "https:", "socks5:", "socks5h:", "socks4:"].includes(u.protocol) || !u.hostname || u.search || u.hash || !["", "/"].includes(u.pathname)) throw Error();
    } catch { return "AGY ACP 代理须为 HTTP(S) 或 SOCKS 地址"; }
  }
  return null;
}

export const isObject = (v: unknown): v is Record<string, any> =>
  !!v && typeof v === "object" && !Array.isArray(v);
const showValue = (v: unknown) => (typeof v === "string" ? v : JSON.stringify(v));
/** 字段值按 JSON 解析（数字、布尔、对象），失败则作为字符串。 */
const parseValue = (text: string): unknown => {
  try {
    return JSON.parse(text);
  } catch {
    return text;
  }
};
const toKv = (obj: unknown): Kv[] =>
  isObject(obj) ? Object.entries(obj).map(([key, value]) => ({ key, value: showValue(value) })) : [];
const fieldsOf = (options: Record<string, any>, skip: string[]): Kv[] =>
  toKv(Object.fromEntries(Object.entries(options).filter(([key]) => !skip.includes(key))));
const fromKv = (rows: Kv[], header: boolean) => {
  const out: Record<string, unknown> = {};
  for (const row of rows) {
    const key = row.key.trim();
    // 请求头保持字符串；字面量 null 表示删除继承的同名头。
    if (key) out[key] = header ? (row.value.trim() === "null" ? null : row.value) : parseValue(row.value);
  }
  return out;
};
/** 关键词以逗号/分号/换行分隔，不分大小写，任一命中即保留。 */
export const splitFilter = (text: string) => text.split(/[,，;；\n]/).map((s) => s.trim()).filter(Boolean);
export const passesFilter = (p: { modelFilter: string }, id: string, name?: string) => {
  const words = splitFilter(p.modelFilter).map((w) => w.toLowerCase());
  return !words.length || words.some((w) => id.toLowerCase().includes(w) || (name ?? "").toLowerCase().includes(w));
};
export const hasVariants = (raw: Record<string, any>) =>
  isObject(raw.variants) && Object.keys(raw.variants).length > 0;

export function parseContextTokens(text: string): number | null {
  const match = /^(\d+)(k)?$/i.exec(text.trim());
  const tokens = match ? Number(match[1]) * (match[2] ? 1000 : 1) : NaN;
  return Number.isSafeInteger(tokens) && tokens > 0 ? tokens : null;
}

function serializeContextRules(rules: ContextRuleDraft[]) {
  return rules.map((rule, index) => {
    const keyword = rule.keyword.trim();
    if (!keyword) throw new Error(`上下文规则 ${index + 1} 的关键词不能为空`);
    const context = parseContextTokens(rule.context);
    if (context === null) throw new Error(`上下文规则 ${index + 1} 请输入正整数或 k 单位，如 100000 / 100k`);
    return { keyword, context };
  });
}

type CatalogField = "name" | "context" | "output";
const original = (m: ModelDraft, k: CatalogField) =>
  String((k === "name" ? m.raw.name : m.raw.limit?.[k]) ?? "").trim();

export function fieldOrigin(m: ModelDraft, k: CatalogField): "manual" | "auto" | "legacy" {
  if (!m[k].trim()) return "auto";
  if (m.raw.fieldSources?.[k] === "manual" || m[k].trim() !== original(m, k)) return "manual";
  return "legacy";
}
const originText = (m: ModelDraft, k: CatalogField) =>
  fieldOrigin(m, k) === "legacy" ? "旧配置，来源未知" : "手动设置";
export function editModelField(m: ModelDraft, k: CatalogField, value: string) {
  m[k] = value;
  m.raw = { ...m.raw, fieldSources: { ...m.raw.fieldSources, [k]: value.trim() ? "manual" : "auto" } };
}

/** Same exact-first matching as the Rust merge; a case-fold only connects a unique pair. */
export function pairedModelId(id: string, from: string[], to: string[]): string | undefined {
  if (to.includes(id)) return id;
  const fold = id.toLowerCase(), candidates = to.filter(k => k.toLowerCase() === fold);
  if (candidates.length !== 1 || from.includes(candidates[0]) || from.filter(k => k.toLowerCase() === fold).length !== 1) return;
  return candidates[0];
}
export function directoryFor(p: ProviderDraft, id: string, models?: Record<string, Record<string, any>>) {
  if (!models) return;
  if (isAgyProvider(p)) return models[id];
  const key = pairedModelId(id, p.models.map(m => m.id.trim()), Object.keys(models));
  if (key === undefined) return;
  const manual=p.models.find(m=>m.id.trim()===id);
  const privateRoute=manual && (manual.fields.some(f=>f.key==="baseURL" || f.key==="baseUrl") || manual.headers.length > 0);
  if (key!==id || privateRoute) {
    const { limit,providerContextCap,providerOutputCap,catalogStaleFields,...display }=models[key];
    return display;
  }
  return models[key];
}
function matchingManual(p: ProviderDraft, id: string, _catalogIds?: string[]) {
  if (!p.models.length) return;
  return p.models.find(m => m.id.trim() === id);
}

export function contextPreview(p: ProviderDraft, id: string, name?: string, catalogContext?: number, cap?: number, nativeSubscription = false, catalogIds?: string[], savedCap?: number): string {
  const m = matchingManual(p, id, catalogIds);
  const format = (n: number) => n % 1000 === 0 ? `${n / 1000}k` : n.toLocaleString();
  if (!isAgyProvider(p) && m && (m.fields.some(f=>f.key==="baseURL" || f.key==="baseUrl") || m.headers.length>0)) {
    catalogContext=undefined;cap=undefined;
  }
  catalogContext = validCap(catalogContext);
  cap = validCap(cap);
  savedCap = validCap(savedCap);
  const capLabel = cap ? "端点上限" : savedCap ? "端点上限（已保存）" : "端点上限";
  cap ??= savedCap;
  const modelName = m?.name.trim() || name || id;
  const rule = p.contextRules.find(({ keyword }) => {
    const word = keyword.trim().toLowerCase();
    return word && (id.toLowerCase().includes(word) || modelName.toLowerCase().includes(word));
  });
  const manual = m && parseContextTokens(m.context);
  const native = p.preset === "codebuddy" || p.api === "codebuddy" || nativeSubscription;
  const tokens = manual || (rule ? parseContextTokens(rule.context) : catalogContext ?? cap ?? 200000);
  if (!tokens) return "上下文规则值无效";
  const usesCap = !manual && !rule && !catalogContext && cap !== undefined;
  const source = manual && m ? originText(m, "context") : rule ? `规则：${rule.keyword.trim()}` :
    catalogContext ? "目录" : usesCap ? `目录无匹配值，${native ? "本地接入端上限" : capLabel}` : "目录无匹配值，默认";
  return cap && cap < tokens ? `${format(cap)} tokens（${capLabel}；${source}：${format(tokens)}）` :
    `${format(tokens)} tokens（${source}）${cap && !usesCap ? ` · ${capLabel} ${format(cap)}` : ""}`;
}

export function outputPreview(p: ProviderDraft, id: string, catalog?: Record<string, any>, catalogIds?: string[], savedCap?: number): string {
  const m = matchingManual(p, id, catalogIds);
  const override = m && validCap(Math.floor(Number(m.output)));
  if(!isAgyProvider(p) && m && (m.fields.some(f=>f.key==="baseURL" || f.key==="baseUrl") || m.headers.length>0)) catalog=undefined;
  const directoryOutput = validCap(catalog?.limit?.output);
  const freshCap = validCap(catalog?.providerOutputCap);
  savedCap = validCap(savedCap);
  const cap = freshCap ?? savedCap;
  const capLabel = freshCap ? "端点上限" : savedCap ? "端点上限（已保存）" : "端点上限";
  const native = p.preset === "codebuddy" || p.api === "codebuddy" || catalog?.nativeSubscription === true;
  const value = override ?? directoryOutput ?? cap ?? 32000;
  const usesCap = !override && !directoryOutput && cap !== undefined;
  const source = override && m ? originText(m, "output") : directoryOutput ? "目录" :
    usesCap ? `目录无匹配值，${native ? "本地接入端上限" : capLabel}` : "目录无匹配值，默认";
  return cap && cap < value ? `${cap.toLocaleString()} tokens（${capLabel}；${source}：${value.toLocaleString()}）` :
    `${value.toLocaleString()} tokens（${source}）${cap && !usesCap ? ` · ${capLabel} ${cap.toLocaleString()}` : ""}`;
}

// Private, in-memory identity for discarding stale UI results. Never logged or persisted.
export const connectionViewKey = (p: ProviderDraft) =>
  isAgyProvider(p) ? JSON.stringify([p.id.trim(), "agy-acp", agyProviderOptions(p)]) :
  JSON.stringify([p.id.trim(), p.preset, p.api, p.baseURL.trim(), p.apiKey, p.headers, p.autoRoute]);

// The raw model object is editable and travels with a draft; it cannot itself
// authorize an old endpoint constraint after that draft's route is changed.
// Capture only the last configuration read from the backend, independently of
// the draft and fetched-directory store. Local login identities must continue
// to come from the backend's account-scoped discovery, not a raw legacy cap.
type EndpointCaps = { context?: number; output?: number };
type SavedEndpointObservation = { connection: string; models: Map<string, { route: string; caps: EndpointCaps }> };
export type SavedEndpointObservations = Map<string, SavedEndpointObservation>;
const modelRouteViewKey = (m: ModelDraft) => JSON.stringify([
  ...["localModel", "relayModel", "relayPath", "relayPreset", "relayApi", "api"].map(k => m.raw[k] ?? null),
  m.fields.filter(f => ["baseURL", "baseUrl", "apiKey"].includes(f.key.trim())), m.headers,
]);
const validCap = (value: unknown) => {
  if (typeof value !== "number" && !(typeof value === "string" && /^\d+$/.test(value.trim()))) return;
  const n=Number(value);
  return Number.isSafeInteger(n) && n > 0 ? n : undefined;
};
export function captureSavedEndpointObservations(providers: ProviderDraft[]): SavedEndpointObservations {
  const observations: SavedEndpointObservations = new Map();
  for (const p of providers) {
    if (isLocalPreset(p.preset)) continue;
    const models: SavedEndpointObservation["models"] = new Map();
    for (const m of p.models) {
      const caps = { context: validCap(m.raw.providerContextCap), output: validCap(m.raw.providerOutputCap) };
      if (m.id.trim() && (caps.context || caps.output)) models.set(m.id.trim(), { route: modelRouteViewKey(m), caps });
    }
    if (models.size) observations.set(p.id.trim(), { connection: connectionViewKey(p), models });
  }
  return observations;
}
export function savedEndpointCaps(p: ProviderDraft, id: string, observations: SavedEndpointObservations): EndpointCaps {
  const saved = observations.get(p.id.trim());
  const matching = p.models.filter(m => m.id.trim() === id);
  if (!saved || saved.connection !== connectionViewKey(p) || matching.length !== 1) return {};
  const record = saved.models.get(id);
  return record && record.route === modelRouteViewKey(matching[0]) ? record.caps : {};
}

const MODEL_LEAF_KEYS = [
  "name",
  "reasoning",
  "modalities",
  "limit",
  "options",
  "variants",
  "api",
  "cost",
  "localModel",
  "fieldSources",
  "providerOutputCap",
  "providerContextCap",
];

function flattenRawModels(models: unknown, prefix = ""): Record<string, Record<string, any>> {
  if (!isObject(models)) return {};
  const out: Record<string, Record<string, any>> = {};
  for (const [key, val] of Object.entries(models)) {
    const fullId = prefix ? `${prefix}/${key}` : key;
    const obj = isObject(val) ? val : {};
    if (!Object.keys(obj).length || MODEL_LEAF_KEYS.some((k) => k in obj)) {
      if (out[fullId]) {
        out[fullId] = {
          ...out[fullId],
          ...obj,
          ...(isObject(out[fullId].limit) || isObject(obj.limit)
            ? { limit: { ...(isObject(out[fullId].limit) ? out[fullId].limit : {}), ...(isObject(obj.limit) ? obj.limit : {}) } }
            : {}),
          ...(isObject(out[fullId].options) || isObject(obj.options)
            ? { options: { ...(isObject(out[fullId].options) ? out[fullId].options : {}), ...(isObject(obj.options) ? obj.options : {}) } }
            : {}),
        };
      } else {
        out[fullId] = obj;
      }
    } else {
      for (const [childId, childObj] of Object.entries(flattenRawModels(obj, fullId))) {
        if (out[childId]) {
          out[childId] = { ...out[childId], ...childObj };
        } else {
          out[childId] = childObj;
        }
      }
    }
  }
  return out;
}

export function modelDraft(id: string, raw: Record<string, any>): ModelDraft {
  const options = isObject(raw.options) ? raw.options : {};
  return {
    id,
    name: raw.fieldSources?.name === "auto" ? "" : raw.name ?? "",
    reasoning: typeof raw.reasoning === "boolean" ? raw.reasoning : hasVariants(raw),
    image: Array.isArray(raw.modalities?.input) && raw.modalities.input.includes("image"),
    context: raw.fieldSources?.context === "auto" ? "" : raw.limit?.context?.toString() ?? "",
    output: raw.fieldSources?.output === "auto" ? "" : raw.limit?.output?.toString() ?? "",
    headers: toKv(options.headers),
    fields: fieldsOf(options, ["headers", ...AGY_OPTIONS]),
    raw,
  };
}

export function providerDraft(id: string, raw: Record<string, any>): ProviderDraft {
  const options = isObject(raw.options) ? raw.options : {};
  if (isAgyProvider(raw) && ((raw.options !== undefined && !isObject(raw.options))
      || AGY_OPTIONS.some(key => Object.hasOwn(options, key) && typeof options[key] !== "string"))) {
    throw new Error("AGY ACP Provider 的账号、代理和 CLI 路径须为字符串");
  }
  if (isAgyProvider(raw) && options.agyProxyMode !== undefined &&
      (!["system","direct","manual"].includes(options.agyProxyMode) ||
       (options.agyProxyMode !== "manual" && !!options.agyProxy?.trim()))) throw new Error("AGY ACP 代理模式与地址不匹配");
  if (raw.contextRules !== undefined && !Array.isArray(raw.contextRules)) throw new Error(`Provider ${id} 的 contextRules 必须是数组`);
  const contextRules = (raw.contextRules ?? []).map((rule: unknown, index: number) => {
    if (!isObject(rule) || typeof rule.keyword !== "string" || typeof rule.context !== "number" || Object.keys(rule).some((key) => !["keyword", "context"].includes(key))) {
      throw new Error(`Provider ${id} 的上下文规则 ${index + 1} 须只包含 keyword 字符串和 context 数字`);
    }
    return { keyword: rule.keyword, context: String(rule.context) };
  });
  // 旧导入项接入统一预设，保留 ID、已选模型和用户覆盖项。
  const legacy = !raw.preset && ["local-codex", "local-claude-code"].find((prefix) =>
    (id === prefix || new RegExp(`^${prefix}-[0-9]+$`).test(id)) &&
    raw.name === (prefix === "local-codex" ? "本地 Codex" : "本地 Claude Code"));
  return {
    id,
    preset: isAgyProvider(raw) ? "agy-acp" : raw.preset === "workbuddy" ? "codebuddy" : typeof raw.preset === "string" ? raw.preset : legacy || "",
    name: raw.name ?? "",
    api: isAgyProvider(raw) ? "agy-acp" : raw.api ?? "",
    baseURL: options.baseURL ?? options.baseUrl ?? "",
    apiKey: options.apiKey ?? "",
    autoRoute: options.autoRoute === true,
    agyAccount: typeof options.agyAccount === "string" ? options.agyAccount : "default",
    agyProxyMode: options.agyProxyMode ?? (typeof options.agyProxy === "string" && options.agyProxy.trim() ? "manual" : "direct"),
    agyProxy: typeof options.agyProxy === "string" ? options.agyProxy : "",
    agyBinary: typeof options.agyBinary === "string" ? options.agyBinary : "",
    modelFilter: Array.isArray(raw.modelFilter) ? raw.modelFilter.join(", ") : "",
    contextRules,
    headers: toKv(options.headers),
    fields: fieldsOf(options, raw.preset === "codebuddy" || raw.preset === "workbuddy" ? [...OPTION_KEYS, "codebuddySource"] : OPTION_KEYS),
    models: Object.entries(flattenRawModels(raw.models)).map(([mid, m]) =>
      modelDraft(mid, m),
    ),
    raw,
  };
}

function setOrDelete(target: Record<string, any>, key: string, value: unknown) {
  if (value === "" || value === undefined || (isObject(value) && !Object.keys(value).length)) delete target[key];
  else target[key] = value;
}

function serializeModel(m: ModelDraft, agy: boolean) {
  const out: Record<string, any> = { ...m.raw };
  setOrDelete(out, "name", m.name.trim());
  const sources = { ...m.raw.fieldSources };
  for (const key of ["name", "context", "output"] as const) {
    const origin = fieldOrigin(m, key);
    if (origin === "manual") sources[key] = origin;
    // Absence means follow the catalog. Never infer intent from equality to a fetched value.
    if (origin === "auto") delete sources[key];
  }
  setOrDelete(out, "fieldSources", sources);
  // 与后端一致：未显式声明时，有 variants 即视为支持思考；仅与默认不同才写出。
  if (m.reasoning === hasVariants(m.raw)) delete out.reasoning;
  else out.reasoning = m.reasoning;
  if (m.image || isObject(m.raw.modalities)) {
    const input: string[] = Array.isArray(m.raw.modalities?.input) ? [...m.raw.modalities.input] : ["text"];
    if (m.image && !input.includes("image")) input.push("image");
    out.modalities = { ...m.raw.modalities, input: m.image ? input : input.filter(type => type !== "image") };
  }
  const limit: Record<string, any> = { ...m.raw.limit };
  for (const key of ["context", "output"] as const) {
    const n = Number(m[key]);
    if (m[key].trim() && Number.isFinite(n) && n > 0) limit[key] = Math.floor(n);
    else delete limit[key];
  }
  setOrDelete(out, "limit", limit);
  const options: Record<string, any> = { ...fromKv(m.fields, false), ...withHeaders(m.headers) };
  for (const key of AGY_OPTIONS) delete options[key];
  if (agy) {
    // Routing/capabilities belong to the selected account's native catalog, not a manual model row.
    for (const key of ["api", "npm", "localAuth", "localModel", "relayModel", "relayPath", "relayPreset", "relayApi", "providerContextCap", "providerOutputCap", "variants", "reasoning", "modalities", "nativeSubscription"]) delete out[key];
    setOrDelete(out, "options", {});
  } else {
    if (out.api === "agy-acp") delete out.api;
    setOrDelete(out, "options", options);
  }
  return out;
}

const withHeaders = (rows: Kv[]) => {
  const headers = fromKv(rows, true);
  return Object.keys(headers).length ? { headers } : {};
};

export function serializeProvider(p: ProviderDraft) {
  const out: Record<string, any> = { ...p.raw };
  setOrDelete(out, "preset", p.preset);
  setOrDelete(out, "name", p.name.trim());
  const agy = isAgyProvider(p);
  setOrDelete(out, "api", agy ? "agy-acp" : p.api);
  setOrDelete(out, "modelFilter", splitFilter(p.modelFilter).length ? splitFilter(p.modelFilter) : "");
  setOrDelete(out, "contextRules", p.contextRules.length ? serializeContextRules(p.contextRules) : "");
  const options: Record<string, any> = { ...fromKv(p.fields, false), baseURL: p.baseURL.trim() };
  // 预设的 Base URL 留空即用默认值，不写空串。
  if (p.preset) setOrDelete(options, "baseURL", options.baseURL);
  setOrDelete(options, "apiKey", isLocalPreset(p.preset) ? "" : p.apiKey.trim());
  // 关闭时写 false（开过的 provider 不能残留 true）；从未开过的不写，避免给所有配置添噪声。
  if (p.autoRoute || (isObject(p.raw.options) && Object.hasOwn(p.raw.options, "autoRoute"))) options.autoRoute = p.autoRoute;
  else delete options.autoRoute;
  for (const key of AGY_OPTIONS) delete options[key];
  if (agy) {
    out.preset = "agy-acp";
    for (const key of ["npm", "localAuth", "relayServer", "relayModel", "relayPath", "relayPreset", "relayApi"]) delete out[key];
    out.options = agyProviderOptions(p);
  } else out.options = { ...options, ...withHeaders(p.headers) };
  const models = Object.fromEntries(p.models.map((m) => [m.id.trim(), serializeModel(m, agy)]));
  // 预设的模型自动拉取，手写模型只用于补充/覆盖，没有就不写。
  if (p.preset) setOrDelete(out, "models", models);
  else out.models = models;
  return out;
}

export function validate(providers: ProviderDraft[], presets: Preset[]): string | null {
  const ids = new Set<string>();
  for (const p of providers) {
    const id = p.id.trim();
    if (!id || id.includes("/")) return "Provider ID 不能为空且不能包含 /";
    if (ids.has(id)) return `Provider ID 重复：${id}`;
    ids.add(id);
    const preset = presets.find((x) => x.id === p.preset);
    if (isAgyProvider(p)) {
      const issue = validateAgyOptions(p);
      if (issue) return "AGY ACP：" + issue;
    } else if (!p.baseURL.trim() && !preset?.baseURL && !preset?.local) return `Provider ${id} 缺少 Base URL`;
    if (!p.api && !p.raw.npm && !preset) return `Provider ${id} 需要选择协议`;
    try { serializeContextRules(p.contextRules); } catch (e) { return `Provider ${id}：${(e as Error).message}`; }
    const models = new Set<string>();
    for (const m of p.models) {
      const mid = m.id.trim();
      if (!mid) return `Provider ${id} 存在空的模型 ID`;
      if (models.has(mid)) return `Provider ${id} 模型 ID 重复：${mid}`;
      models.add(mid);
    }
  }
  return null;
}

/** MCP 是用户信任的程序/服务；不从服务端 annotations 推断只读授权。 */
export function parseMcpServers(text: string): Record<string, any> {
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    throw new Error("MCP：请输入有效 JSON（不支持注释）；用 {} 清空服务器。");
  }
  if (!isObject(parsed)) throw new Error("MCP：mcpServers 必须是服务器名称到配置的 JSON 对象，不能是数组或 null。");
  // 允许整段粘贴别处配置：顶层只有 mcpServers 包装时取内部。
  const namedMcpServers = isObject(parsed.mcpServers) && (typeof parsed.mcpServers.command === "string" || typeof parsed.mcpServers.url === "string");
  const servers = Object.keys(parsed).length === 1 && isObject(parsed.mcpServers) && !namedMcpServers ? parsed.mcpServers : parsed;
  if (Object.keys(servers).length > 64) throw new Error("MCP：最多配置 64 个服务器（包括禁用项）。");
  // 与 lyra/mcp/configuration.rs 一致（后端为准），长度按 UTF-8 字节计，不展开凭据。
  const encoder = new TextEncoder();
  const validText = (value: unknown, max: number): value is string =>
    typeof value === "string" && encoder.encode(value).length <= max && !value.includes("\0");
  const keys = ["enabled", "disabled", "command", "args", "env", "cwd", "url", "headers", "useProxy", "startup_timeout_ms", "request_timeout_ms", "readOnlyTools"];
  for (const [name, server] of Object.entries(servers)) {
    const fail = (message: string): never => { throw new Error(`MCP「${name}」：${message}`); };
    if (!name.trim()) fail("服务器名称不能为空。");
    if (!validText(name, 128) || /[\x00-\x1f\x7f-\x9f]/.test(name)) fail("服务器名称不能超过 128 字节或包含控制字符。");
    if (!isObject(server)) fail("服务器配置必须是对象。");
    if (keys.some((key) => server[key] === null)) fail("已支持的字段值不能为 null；不需要的字段请删除。");
    for (const key of ["enabled", "disabled", "useProxy"]) {
      if (server[key] !== undefined && typeof server[key] !== "boolean") fail(`${key} 必须是 true 或 false。`);
    }
    if (server.readOnlyTools !== undefined && (!Array.isArray(server.readOnlyTools) || server.readOnlyTools.some((tool: unknown) => !validText(tool, 128) || !tool.trim() || /[\x00-\x1f\x7f-\x9f]/.test(tool)) || new Set(server.readOnlyTools).size > 64)) {
      fail("readOnlyTools 最多包含 64 个不同工具名；每项须为 1–128 字节的非空字符串，不含控制字符。省略或 [] 表示不授权只读调用。");
    }
    for (const key of ["startup_timeout_ms", "request_timeout_ms"]) {
      if (server[key] !== undefined && (!Number.isSafeInteger(server[key]) || server[key] < 1 || server[key] > 600_000)) {
        fail(`${key} 必须是 1–600000 的整数（毫秒）。`);
      }
    }
    const command = Object.hasOwn(server, "command");
    const url = Object.hasOwn(server, "url");
    if (command === url) fail("command（stdio）和 url（HTTP）必须且只能填写一个。");
    const endpoint = command ? "command" : "url";
    if (typeof server[endpoint] !== "string" || !server[endpoint].trim()) fail(`${endpoint} 必须是非空字符串。`);
    if (url) {
      const parsed = URL.canParse(server.url) ? new URL(server.url) : null;
      if (!parsed) fail("url 必须是完整的 http:// 或 https:// 地址，不能含凭据或 # 片段。");
      else {
        if (!["http:", "https:"].includes(parsed.protocol) || !parsed.hostname || parsed.username || parsed.password || server.url.includes("#")) {
          fail("url 必须包含主机，且不能含凭据或片段。");
        }
      }
    }
    for (const key of command ? ["headers", "useProxy"] : ["args", "env", "cwd"]) {
      if (Object.hasOwn(server, key)) fail(`${endpoint} 配置不能包含 ${key}，请勿混合 stdio 和 HTTP 字段。`);
    }
    if (command && !validText(server.command, 4096)) fail("command 最多 4096 字节，不能含 NUL。");
    if (server.cwd !== undefined && (typeof server.cwd !== "string" || !/^(\/|[A-Za-z]:[\\/]|\\\\)/.test(server.cwd) || server.cwd.includes("\0"))) fail("cwd 必须是绝对目录路径，不能含 NUL；省略时固定为会话初始目录。");
    if (server.args !== undefined && (!Array.isArray(server.args) || server.args.length > 128 || server.args.some((arg: unknown) => !validText(arg, 65_536)))) {
      fail("args 必须是最多 128 项的字符串数组，每项最多 65536 字节且不含 NUL。");
    }
    for (const key of ["env", "headers"]) {
      if (server[key] === undefined) continue;
      if (!isObject(server[key]) || Object.keys(server[key]).length > 64) fail(`${key} 必须是最多 64 项的字符串值对象。`);
      const names = new Set<string>();
      for (const [name, value] of Object.entries(server[key])) {
        if (!validText(value, 65_536)) fail(`${key} 的值须为字符串，最多 65536 字节且不含 NUL。`);
        if (key === "env" && (!name || !validText(name, 256) || name.includes("="))) fail("env 名称须为 1–256 字节，不含 = 或 NUL。");
        if (key === "headers") {
          const lower = name.toLowerCase();
          if (!name || /[^!#$%&'*+.^_`|~0-9A-Za-z-]/.test(name)) fail("headers 包含无效的 HTTP 头名称。");
          if (names.has(lower) || ["host", "content-length", "transfer-encoding", "connection", "content-type", "accept", "mcp-session-id", "mcp-protocol-version"].includes(lower)) {
            fail("headers 不能覆盖协议保留头，或包含大小写重复的名称。");
          }
          names.add(lower);
        }
        const unresolved = (value as string).replace(/\{env:([^}]*)(\}|$)/g, (_, name: string, closing: string) => {
          if (closing !== "}" || !name || name.length > 256 || /[^A-Za-z0-9_]/.test(name)) fail(`${key} 包含无效或未闭合的 {env:NAME} 占位符。`);
          return "placeholder";
        });
        if (!validText(unresolved, 65_536)) fail(`${key} 占位符替换后的值超过 65536 字节。`);
        if (key === "headers" && /[^\x20-\x7e\t]/.test(unresolved)) fail("headers 的值只能含可见 ASCII 字符、空格或制表符。");
      }
    }
  }
  return servers;
}

export type McpServerDraft = { name: string; json: string };
export type KvRow = Kv;
export type McpTransportKind = "stdio" | "http";

export type McpServerFormState = {
  name: string;
  enabled: boolean;
  transport: McpTransportKind;
  command: string;
  args: string[];
  cwd: string;
  env: KvRow[];
  url: string;
  headers: KvRow[];
  useProxy: boolean;
  startupTimeoutMs: string;
  requestTimeoutMs: string;
  readOnlyTools: string[];
  extraFields: Record<string, unknown>;
};

const MCP_KNOWN_KEYS = new Set([
  "enabled",
  "disabled",
  "command",
  "args",
  "env",
  "cwd",
  "url",
  "headers",
  "useProxy",
  "startup_timeout_ms",
  "request_timeout_ms",
  "readOnlyTools",
]);

function cloneUnknown<T>(value: T): T {
  try {
    return structuredClone(value);
  } catch {
    return value;
  }
}

function uniqueMcpName(base: string, existingNames: Iterable<string>): string {
  const taken = new Set(Array.from(existingNames, (item) => item.trim()).filter(Boolean));
  if (!taken.has(base)) return base;
  for (let n = 2; ; n++) {
    const candidate = `${base}-${n}`;
    if (!taken.has(candidate)) return candidate;
  }
}

export function createStdioMcpStarterDraft(existingNames: string[] = []): McpServerDraft {
  return {
    name: uniqueMcpName("local-mcp", existingNames),
    json: JSON.stringify(
      {
        command: "npx",
        args: ["-y", "@modelcontextprotocol/server-everything"],
        enabled: true,
      },
      null,
      2,
    ),
  };
}

export function createHttpMcpStarterDraft(existingNames: string[] = []): McpServerDraft {
  return {
    name: uniqueMcpName("remote-mcp", existingNames),
    json: JSON.stringify(
      {
        url: "https://example.com/mcp",
        enabled: true,
      },
      null,
      2,
    ),
  };
}

/** Each editor accepts a server object, a single named server, or a mcpServers wrapper. */
export function parseMcpServer(text: string): { root: Record<string, any>; server: Record<string, any>; name?: string } {
  let root: unknown;
  try { root = JSON.parse(text); } catch { throw new Error("请输入有效的 MCP JSON（不支持注释）。"); }
  if (!isObject(root)) throw new Error("MCP 配置必须是 JSON 对象。");
  const direct = typeof root.command === "string" || typeof root.url === "string";
  const wrapped = !direct && isObject(root.mcpServers) && typeof root.mcpServers.command !== "string" && typeof root.mcpServers.url !== "string";
  const map = wrapped ? root.mcpServers :
    !direct && Object.keys(root).length === 1 && isObject(Object.values(root)[0]) ? root : null;
  if (map === null) return { root, server: root };
  if (!isObject(map) || Object.keys(map).length !== 1) throw new Error("每个 JSON 只能包含一个 MCP 服务器。");
  const [name, server] = Object.entries(map)[0];
  if (!isObject(server)) throw new Error("MCP 服务器配置必须是 JSON 对象。");
  return { root, server, name };
}

export function mcpFormFromDraft(draft: McpServerDraft): McpServerFormState | null {
  let parsed: { root: Record<string, any>; server: Record<string, any>; name?: string };
  try {
    parsed = parseMcpServer(draft.json);
  } catch {
    return null;
  }
  const server = parsed.server;
  const hasCommand = Object.hasOwn(server, "command");
  const hasUrl = Object.hasOwn(server, "url");
  const hasHeaders = Object.hasOwn(server, "headers");
  const transport: McpTransportKind = (hasUrl && !hasCommand) || (!hasCommand && hasHeaders) ? "http" : "stdio";
  const enabled = server.enabled === undefined ? server.disabled !== true : server.enabled !== false;
  const extraFields: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(server)) {
    if (!MCP_KNOWN_KEYS.has(key)) extraFields[key] = cloneUnknown(value);
  }
  return {
    name: draft.name.trim() ? draft.name : (parsed.name ?? draft.name),
    enabled,
    transport,
    command: typeof server.command === "string" ? server.command : "",
    args: Array.isArray(server.args) ? server.args.map((arg) => (typeof arg === "string" ? arg : showValue(arg))) : [],
    cwd: typeof server.cwd === "string" ? server.cwd : "",
    env: toKv(server.env),
    url: typeof server.url === "string" ? server.url : "",
    headers: toKv(server.headers),
    useProxy: server.useProxy === true,
    startupTimeoutMs: server.startup_timeout_ms !== undefined && server.startup_timeout_ms !== null ? String(server.startup_timeout_ms) : "",
    requestTimeoutMs: server.request_timeout_ms !== undefined && server.request_timeout_ms !== null ? String(server.request_timeout_ms) : "",
    readOnlyTools: Array.isArray(server.readOnlyTools)
      ? server.readOnlyTools.filter((tool): tool is string => typeof tool === "string")
      : [],
    extraFields,
  };
}

function parseTimeoutInput(raw: string): number | string | undefined {
  const trimmed = raw.trim();
  if (!trimmed) return undefined;
  const num = Number(trimmed);
  return Number.isFinite(num) ? num : trimmed;
}

function stringMapFromKv(rows: KvRow[]): Record<string, string> {
  const out: Record<string, string> = {};
  for (const row of rows) {
    const key = row.key.trim();
    if (key) out[key] = row.value;
  }
  return out;
}

export function mcpDraftFromForm(form: McpServerFormState): McpServerDraft {
  const out: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(form.extraFields ?? {})) {
    if (!MCP_KNOWN_KEYS.has(key)) out[key] = cloneUnknown(value);
  }
  if (form.transport === "stdio") {
    out.command = form.command;
    if (form.args.length > 0) out.args = [...form.args];
    if (form.cwd.trim()) out.cwd = form.cwd;
    const env = stringMapFromKv(form.env);
    if (Object.keys(env).length > 0) out.env = env;
  } else {
    out.url = form.url.trim();
    const headers = stringMapFromKv(form.headers);
    if (Object.keys(headers).length > 0) out.headers = headers;
    if (form.useProxy) out.useProxy = true;
  }
  out.enabled = form.enabled;
  const startupTimeout = parseTimeoutInput(form.startupTimeoutMs);
  if (startupTimeout !== undefined) out.startup_timeout_ms = startupTimeout;
  const requestTimeout = parseTimeoutInput(form.requestTimeoutMs);
  if (requestTimeout !== undefined) out.request_timeout_ms = requestTimeout;
  if (form.readOnlyTools.length > 0) out.readOnlyTools = [...form.readOnlyTools];
  return {
    name: form.name,
    json: JSON.stringify(out, null, 2),
  };
}

export function mcpServerSummary(draft: McpServerDraft): { transport: "stdio" | "http" | "unknown"; endpoint: string; enabled: boolean } {
  let parsed: { root: Record<string, any>; server: Record<string, any>; name?: string };
  try {
    parsed = parseMcpServer(draft.json);
  } catch {
    return { transport: "unknown", endpoint: "", enabled: true };
  }
  const server = parsed.server;
  const enabled = server.enabled === undefined ? server.disabled !== true : server.enabled !== false;
  const hasCommand = typeof server.command === "string";
  const hasUrl = typeof server.url === "string";
  if (hasCommand && !Object.hasOwn(server, "url")) {
    const args = Array.isArray(server.args) ? server.args.filter((a): a is string => typeof a === "string") : [];
    const endpoint = [server.command.trim(), ...args].filter(Boolean).join(" ");
    return { transport: "stdio", endpoint, enabled };
  }
  if (hasUrl && !Object.hasOwn(server, "command")) {
    return { transport: "http", endpoint: server.url.trim(), enabled };
  }
  return { transport: "unknown", endpoint: "", enabled };
}

export function validateMcpServerDraft(draft: McpServerDraft, allDrafts: McpServerDraft[], index: number): string | null {
  let parsed: { root: Record<string, any>; server: Record<string, any>; name?: string };
  try {
    parsed = parseMcpServer(draft.json);
  } catch (e) {
    return e instanceof Error ? e.message : String(e);
  }
  const name = draft.name.trim() ? draft.name : (parsed.name ?? "");
  if (!name.trim()) return "MCP 服务器名称不能为空。";
  for (let i = 0; i < allDrafts.length; i++) {
    if (i === index) continue;
    const other = allDrafts[i];
    let otherName = other.name.trim() ? other.name : "";
    if (!otherName) {
      try {
        otherName = parseMcpServer(other.json).name ?? "";
      } catch {
        otherName = "";
      }
    }
    if (otherName && otherName === name) return `MCP 服务器名称重复：${name}。`;
  }
  try {
    parseMcpServers(JSON.stringify(Object.fromEntries([[name, parsed.server]])));
  } catch (e) {
    return e instanceof Error ? e.message : String(e);
  }
  if (allDrafts.length > 64) return "MCP：最多配置 64 个服务器（包括禁用项）。";
  return null;
}

function inferImportedServerName(server: Record<string, unknown>): string {
  const sanitize = (raw: string) =>
    raw.replace(/[^A-Za-z0-9._-]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 48);
  if (typeof server.url === "string" && URL.canParse(server.url)) {
    const host = sanitize(new URL(server.url).hostname);
    if (host) return host;
    return "remote-mcp";
  }
  if (typeof server.command === "string") {
    const base = server.command.trim().split(/[\\/]/).pop()?.replace(/\.(exe|cmd|bat|mjs|cjs|js|py)$/i, "") ?? "";
    const runners = new Set(["npx", "uvx", "node", "python", "python3", "bunx", "pnpm", "deno", "docker"]);
    if (runners.has(base.toLowerCase()) && Array.isArray(server.args)) {
      for (const arg of server.args) {
        if (typeof arg !== "string") continue;
        const trimmed = arg.trim();
        if (!trimmed || trimmed.startsWith("-") || /^(\/|[A-Za-z]:[\\/])/.test(trimmed)) continue;
        const segment = trimmed.split(/[\\/]/).pop()?.replace(/\.(mjs|cjs|js|ts|py)$/i, "") ?? "";
        const cleaned = sanitize(segment);
        if (cleaned) return cleaned;
      }
    }
    const cleaned = sanitize(base);
    if (cleaned) return cleaned;
  }
  return "mcp-server";
}

export function importMcpServersFromJson(rawText: string): { drafts: McpServerDraft[]; count: number } {
  let parsed: unknown;
  try {
    parsed = JSON.parse(rawText);
  } catch {
    throw new Error("导入失败：请输入有效 JSON（不支持注释）。");
  }
  if (!isObject(parsed)) throw new Error("导入失败：JSON 顶层必须是对象。");
  const isDirectServer = typeof parsed.command === "string" || typeof parsed.url === "string";
  if (isDirectServer) {
    const inferred = inferImportedServerName(parsed);
    const validated = parseMcpServers(JSON.stringify({ [inferred]: parsed }));
    const drafts = mcpServerDrafts(validated);
    return { drafts, count: drafts.length };
  }
  const servers = parseMcpServers(rawText);
  const drafts = mcpServerDrafts(servers);
  if (drafts.length === 0) throw new Error("导入失败：未找到任何 MCP 服务器配置。");
  return { drafts, count: drafts.length };
}

export function mcpServerDrafts(value: unknown): McpServerDraft[] {
  if (value === undefined) return [];
  if (!isObject(value)) throw new Error("MCP：mcpServers 必须是 JSON 对象。");
  return Object.entries(value).map(([name, server]) => ({ name, json: JSON.stringify(server, null, 2) }));
}

export function mcpServersFromDrafts(rows: McpServerDraft[]): Record<string, any> {
  const names = new Set<string>();
  const entries = rows.map((row) => {
    const parsed = parseMcpServer(row.json);
    const name = row.name.trim() ? row.name : parsed.name ?? "";
    if (!name.trim()) throw new Error("MCP 服务器名称不能为空。");
    if (names.has(name)) throw new Error(`MCP 服务器名称重复：${name}。`);
    names.add(name);
    return [name, parsed.server];
  });
  return parseMcpServers(JSON.stringify(Object.fromEntries(entries)));
}

export type LyraDraft = { model: string; providers: ProviderDraft[]; mcpServers: string };

export function draftFromConfig(raw: Record<string, any>): LyraDraft {
  const providers = isObject(raw.provider) ? raw.provider : {};
  return {
    model: typeof raw.model === "string" ? raw.model : "",
    providers: Object.entries(providers)
      .filter(([, p]) => !isObject(p) || !isRetiredProvider(p))
      .map(([id, p]) => providerDraft(id, isObject(p) ? p : {})),
    mcpServers: JSON.stringify(raw.mcpServers === undefined ? {} : raw.mcpServers, null, 2),
  };
}

/** raw 为加载时的完整配置，未接管的顶层键原样保留。 */
export function configFromDraft(raw: Record<string, any>, draft: LyraDraft) {
  const mcpServers = parseMcpServers(draft.mcpServers);
  const config: Record<string, any> = { ...raw };
  if (Object.keys(mcpServers).length || Object.hasOwn(raw, "mcpServers")) config.mcpServers = mcpServers;
  setOrDelete(config, "model", draft.model);
  config.provider = Object.fromEntries(draft.providers.map((p) => [p.id.trim(), serializeProvider(p)]));
  return config;
}
