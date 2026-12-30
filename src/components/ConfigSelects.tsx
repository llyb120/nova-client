import { createMemo } from "solid-js";
import {
  ALL_AGENT_KINDS,
  ensureModelOptions,
  lastUsed,
  modelChoices,
  modelFavoriteIds,
  resolveAvailableModel,
  state,
} from "../store";
import { isSupportedAgentKind, type AgentKind, type ModelChoice, type ModelOptions, type TerminalMenuItem } from "../types";
import { agentLabel, terminalCliLabel } from "../utils";
import { acpVariants, foldEfforts as foldModelEfforts, splitEffort, stepEffort } from "../modelEfforts";
import { recentModelRank, rememberModelPick } from "../modelRecency";
import { SearchSelect, type SelectOption } from "./SearchSelect";

/** 模型/模式选项来源：漫游时返回对端（host）的列表；返回 undefined 表示用本机全局列表。 */
export type ModelOptionsSource = (agentKind: AgentKind) => ModelOptions | null | undefined;

/** Names are display text, not IDs. New hosts supply both parts, so even model/provider
 *  names containing " / " or " · " stay intact. For older peers, only a variant wire
 *  value can introduce an effort suffix, and only after the provider boundary. */
function pickerParts(choice: ModelChoice, lyra: boolean) {
  const { name, value, _meta } = choice;
  const provider = _meta?.["nova.ai/pickerProvider"];
  const model = _meta?.["nova.ai/pickerModel"];
  if (typeof provider === "string" && typeof model === "string") {
    const base = `${provider} / ${model}`;
    return { vendor: provider, model, tail: name.startsWith(base + " · ") ? name.slice(base.length) : "",
      native: _meta?.["nova.ai/nativeAcp"] === true && name === base };
  }
  const boundary = lyra ? name.lastIndexOf(" / ") : -1;
  const vendor = boundary >= 0 ? name.slice(0, boundary) : "";
  const short = boundary >= 0 ? name.slice(boundary + 3) : name;
  const cut = splitEffort(value, lyra) ? short.lastIndexOf(" · ") : -1;
  return { vendor, model: cut > 0 ? short.slice(0, cut) : short, tail: cut > 0 ? short.slice(cut) : "", native: false };
}

const modelGroup = (name: string) => name.replace(/[-_]+/g, " ").replace(/\s+/g, " ").trim();

/** 不改变型号身份的修饰词：等级（Pro/Max/Plus）与包装形式（1M 上下文 / Thinking / Preview / latest）。
 *  带不带都算同一个模型的不同版本。Flash / Fast / Mini / Lite / Code 这类是另一条产品线，不在此列。 */
const NEUTRAL_WORDS = new Set([
  "pro", "max", "ultra", "plus", "turbo", "high", "low", "xhigh", "highspeed", "premium",
  "m", "thinking", "preview", "latest", "exp",
]);

/** 同一模型只留最高版本（有 Claude Haiku 5.5 就不显示 4.5）：把名字里的数字和修饰词
 *  剥掉后完全一致才算同一模型的版本（Claude Sonnet 4.6 Thinking / 1M → 5.5、Kimi K3 → K3.1 Pro、
 *  DeepSeek V4 Flash → V4.1 Flash）；GPT-5.4 Mini、Gemini 3.5 Flash Lite、Opus 5.5 Fast
 *  这些是另一条线，各自保留。版本取名字里第一段数字。
 *  当前选中和收藏的模型不隐藏，否则选择会凭空消失。 */
export function latestModels(options: SelectOption[], keep?: string): SelectOption[] {
  /** a 版本是否高于 b（逐段比较，缺段按 0） */
  const higher = (a: number[], b: number[]) => {
    for (let i = 0; i < Math.max(a.length, b.length); i++) {
      const d = (a[i] ?? 0) - (b[i] ?? 0);
      if (d) return d > 0;
    }
    return false;
  };
  const pinned = (o: SelectOption) =>
    (!!keep &&
      (o.title === keep ||
        o.value === keep ||
        !!o.efforts?.some((e) => e.title === keep || e.value === keep))) ||
    [o, ...(o.efforts ?? [])].some(
      (x) => !!x.favoriteId && modelFavoriteIds().includes(x.favoriteId),
    );
  const identity = (o: SelectOption) => {
    const name = o.group ?? o.label;
    const version = /\d+(?:\.\d+)*/.exec(name)?.[0];
    const core = name
      .toLowerCase()
      .replace(/\d+(?:\.\d+)*/g, " ") // 含 1M / 27B 里的数字
      .split(/[^\p{L}]+/u)
      .filter((w) => w && !NEUTRAL_WORDS.has(w))
      .join(" ");
    return { core, version: version ? version.split(".").map(Number) : null };
  };
  const parsed = options.map((o) => ({ o, ...identity(o) }));
  return parsed
    .filter(
      ({ o, core, version }) =>
        o.nativeCatalog ||
        !version ||
        pinned(o) ||
        !parsed.some(
          (other) =>
            !other.o.nativeCatalog &&
            other.core === core &&
            other.version !== null &&
            higher(other.version, version),
        ),
    )
    .map(({ o }) => o);
}

const fmt = (n: number) => String(Math.round(n * 100) / 100);

/** 把「后端 + 模型」编码进单个下拉 value，多后端时一次提交后端与模型。 */
const encodeModelValue = (agentKind: AgentKind, value: string) =>
  `${agentKind}:${encodeURIComponent(value)}`;
const terminalValue = (id: string) => `terminal:${id}`;

function decodeModelValue(value: string): { agentKind: AgentKind; model: string } | null {
  const i = value.indexOf(":");
  if (i <= 0) return null;
  const agentKind = value.slice(0, i) as AgentKind;
  if (!ALL_AGENT_KINDS.includes(agentKind)) return null;
  return { agentKind, model: decodeURIComponent(value.slice(i + 1)) };
}

/** 本地 CodeBuddy provider 的积分倍率随 description 下发。 */
function creditsText(description?: string): string | undefined {
  if (!description) return undefined;
  const m = description.match(/^\s*[x×]\s*(\d+(?:\.\d+)?)\s*$/i)
    ?? description.match(/x?\s*([\d.]+)\s*credits/i);
  if (!m) return /credits/i.test(description) ? description.trim() : undefined;
  const n = Number(m[1]);
  return Number.isFinite(n) ? `${fmt(n)}×` : `${m[1]}×`;
}

/** 把某后端的模型列表映射为下拉选项；merged 时附带后端信息并编码 value。
 *  source 显式传入时用它（漫游用对端列表），不传则用本机全局列表。
 *  foldEfforts：同一模型的各强度收成一项，强度放进 efforts 作为下一级；
 *  直接选模型本身提交基础模型（后端默认强度，Claude 有 default 档时用它）。
 *  keep：当前选中的原始模型，版本去重时保留，避免选中项从列表里消失。 */
export function modelOptionsOf(
  agentKind: AgentKind,
  merged: boolean,
  source?: ModelOptions | null,
  foldEfforts = false,
  keep?: string,
  isolatedDraft = false,
): SelectOption[] {
  if (!isSupportedAgentKind(agentKind)) return [];
  const encode = (value: string) => (merged ? encodeModelValue(agentKind, value) : value);
  const config = (source !== undefined ? source : state.modelOptions[agentKind])?.configOptions;
  const effortConfig = config?.find((o) => o.id === "thought_level");
  // 与 ACP 展开模型档位时的默认解析一致；漫游/共享使用传入的配置。
  const acpEffort = effortConfig
    ? effortConfig.currentValue
    : undefined;
  const defaultEfforts = new Map<string, string>();
  const rawChoices = modelChoices(agentKind, source).filter(m => !isolatedDraft || m._meta?.["nova.ai/botUnavailable"] !== true);
  // 去重：先按 value 精确去重（保留字段更完整的一条）；再对 Lyra 同一 provider 下的滚动别名与日期快照/厂商前缀同名条目去重。
  const byValue = new Map<string, (typeof rawChoices)[number]>();
  for (const item of rawChoices) {
    const prev = byValue.get(item.value);
    if (!prev) {
      byValue.set(item.value, item);
    } else {
      byValue.set(item.value, {
        ...prev,
        ...item,
        name: prev.name || item.name,
        description: prev.description ?? item.description,
        _meta: { ...item._meta, ...prev._meta },
      });
    }
  }
  const uniqueChoices = [...byValue.values()].map(c => ({ ...c, ...pickerParts(c, agentKind === "lyra") }));
  const choices = (() => {
    if (agentKind !== "lyra") return uniqueChoices;
    const stripSnap = (id: string): string | null => {
      const m10 = /^(.+)-(20\d{2})-(0[1-9]|1[0-2])-(0[1-9]|[12]\d|3[01])$/.exec(id);
      if (m10) return m10[1];
      const m8 = /^(.+)-(20\d{2})(0[1-9]|1[0-2])(0[1-9]|[12]\d|3[01])$/.exec(id);
      if (m8) return m8[1];
      const m6 = /^(.+)-(2\d|3\d)(0[1-9]|1[0-2])(0[1-9]|[12]\d|3[01])$/.exec(id);
      if (m6) return m6[1];
      const m4 = /^(.+)-(0[1-9]|1[0-2])(0[1-9]|[12]\d|3[01])$/.exec(id);
      if (m4) return m4[1];
      if (id.length > 7 && id.toLowerCase().endsWith("-latest")) return id.slice(0, -7);
      return null;
    };
    const vendorRe = /^(?:openai|anthropic|deepseek|deepseek-ai|google|xai|x-ai|zhipuai|zai|z-ai|thudm|moonshotai|moonshotai-cn|moonshot|kimi|alibaba|alibaba-cn|qwen|minimax|minimax-cn|minimaxai)\/(.+)$/i;
    const canonKey = (id: string) => {
      const v = vendorRe.exec(id)?.[1] ?? id;
      const base = stripSnap(v) ?? v;
      return base.toLowerCase().replace(/[_.]/g, "-");
    };
    const baseOf = (val: string) => splitEffort(val, true)?.[0] ?? val;
    const keepBase = keep ? baseOf(keep) : "";
    const favList = modelFavoriteIds();
    const isFavBase = (base: string) =>
      favList.some((fid) => fid === `lyra:${encodeURIComponent(base)}` || fid.startsWith(`lyra:${encodeURIComponent(base + "/variant/")}`));
    type BaseInfo = {
      base: string;
      provider: string;
      modelId: string;
      canon: string;
      normName: string;
      hasHumanName: boolean;
      dated: boolean;
      count: number;
    };
    const baseMap = new Map<string, BaseInfo>();
    for (const c of uniqueChoices) {
      // The native catalog uses exact, case-sensitive IDs; HTTP alias heuristics do not apply.
      if (c.native) continue;
      const base = baseOf(c.value);
      const slash = base.indexOf("/");
      if (slash <= 0) continue;
      const provider = base.slice(0, slash);
      const modelId = base.slice(slash + 1);
      if (modelId === "codebuddy" || modelId === "workbuddy") continue;
      let info = baseMap.get(base);
      if (!info) {
        const rawModelName = c.model.trim();
        const hasHumanName = Boolean(rawModelName) && rawModelName.toLowerCase() !== modelId.toLowerCase();
        info = {
          base,
          provider,
          modelId,
          canon: canonKey(modelId),
          normName: modelGroup(c.model).toLowerCase(),
          hasHumanName,
          dated: stripSnap(modelId) !== null,
          count: 0,
        };
        baseMap.set(base, info);
      }
      info.count += 1;
    }
    const score = (b: BaseInfo) => [
      b.base === keepBase ? 1 : 0,
      isFavBase(b.base) ? 1 : 0,
      b.hasHumanName ? 1 : 0,
      b.dated ? 0 : 1,
      b.modelId.includes("/") ? 0 : 1,
      b.count,
    ];
    const better = (a: BaseInfo, b: BaseInfo) => {
      const sa = score(a);
      const sb = score(b);
      for (let i = 0; i < sa.length; i++) {
        if (sa[i] !== sb[i]) return sa[i] > sb[i];
      }
      return false;
    };
    const groups: BaseInfo[] = [];
    const droppedBases = new Set<string>();
    for (const info of baseMap.values()) {
      const idx = groups.findIndex((g) => {
        if (g.provider !== info.provider) return false;
        if (g.modelId.toLowerCase() === info.modelId.toLowerCase()) return true;
        if (g.canon !== info.canon) return false;
        if (g.hasHumanName && info.hasHumanName) return g.normName === info.normName;
        if (g.hasHumanName !== info.hasHumanName) return g.dated !== info.dated;
        return false;
      });
      if (idx < 0) {
        groups.push(info);
      } else if (better(info, groups[idx])) {
        droppedBases.add(groups[idx].base);
        groups[idx] = info;
      } else {
        droppedBases.add(info.base);
      }
    }
    const keptChoices = droppedBases.size ? uniqueChoices.filter((c) => c.native || !droppedBases.has(baseOf(c.value))) : uniqueChoices;
    const baseNameMap = new Map<string, string>();
    for (const c of keptChoices) {
      const base = baseOf(c.value);
      if (!c.native && !baseNameMap.has(base)) baseNameMap.set(base, c.model.trim());
    }
    return keptChoices.map((c) => {
      const base = baseOf(c.value);
      if (c.native || !base.endsWith("-paid")) return c;
      const siblingBase = base.slice(0, -5);
      const siblingName = baseNameMap.get(siblingBase);
      if (!siblingName || siblingName.toLowerCase() !== c.model.trim().toLowerCase() || /paid/i.test(c.model)) return c;
      const model = c.model.trim() + " (Paid)";
      return { ...c, model, name: `${c.vendor ? c.vendor + " / " : ""}${model}${c.tail}` };
    });
  })();
  const nativeChoices = choices.filter(c => c.native || agentKind !== "lyra");
  const nativeVariants = acpVariants(nativeChoices.map(c => ({ value: c.value, name: c.model })));
  const nativeIds = new Set(choices.filter(c => c.native).map(c => c.value));
  // 有 DeepSeek V4.1 Flash 时，旧的 V4 Flash / V4 Pro 都已被取代，不再列出。
  const retiredDeepSeek = choices.some((m) => /deepseek.*v4\.1[-_\s]*flash/i.test(`${m.name} ${m.value}`));
  const flat = choices
    // 供应商的「默认模型」占位项（含 Devin 的「跟随 CLI 默认模型」）是别名，不与具体型号并列；
    // gpt-live / gpt-image、grok-imagine（出图/视频）不是对话型号、gpt-5.5 已被更新版本取代，都不列；正选着时仍保留，避免选中项消失
    .filter((m) => !/默认模型）|gpt-?5[.-]5|gpt-?(?:live|image)|grok[\s_-]*imagine/i.test(m.name) || m.value === keep)
    .filter((m) => !retiredDeepSeek || m.value === keep || !/deepseek.*v4(?!\.\d)[-_\s]*(?:flash|pro)/i.test(`${m.name} ${m.value}`))
    .map((m): SelectOption => {
    const variant = nativeVariants.get(m.value);
    const label = variant ? m.name.replace(/\s+\((\w+)\)$/, " · $1") : m.name;
    const effort = m._meta?.["nova.ai/defaultReasoningEffort"] ?? acpEffort;
    if (typeof effort === "string" && effort) {
      defaultEfforts.set(variant?.[0] ?? splitEffort(m.value, agentKind === "lyra")?.[0] ?? m.value, effort);
    }
    const metaVision =
      m._meta?.["cognition.ai/supportsImages"] ?? m._meta?.["codex.ai/supportsImages"];
    // 本地 provider 使用模型 description 里的积分倍率
    const credits = creditsText(m.description);
    return {
      value: encode(m.value),
      label,
      effortBaseLabel: variant ? m.name.replace(/\s+\(\w+\)$/, "")
        : m.tail ? m.name.slice(0, -m.tail.length) : m.name,
      nativeCatalog: m.native,
      title: m.value,
      group: modelGroup(variant ? m.model.replace(/\s+\(\w+\)$/, "") : m.model),
      vendor: agentKind === "lyra" ? m.vendor : agentLabel(agentKind),
      detail: credits,
      detailTitle: credits && m.description ? `积分倍率：${m.description.trim()}` : undefined,
      vision: typeof metaVision === "boolean" ? metaVision : false,
      favoriteId: `${agentKind}:${encodeURIComponent(m.value)}`,
    };
  });
  if (!foldEfforts) return sortModelOptions(latestModels(flat, keep));
  return sortModelOptions(latestModels(
    foldModelEfforts(flat, agentKind === "lyra", encode, (v) => `${agentKind}:${encodeURIComponent(v)}`, defaultEfforts, nativeVariants, nativeIds),
    keep,
  ));
}

/** Alt+滚轮调档：在当前模型的强度档间走一步（delta > 0 更强），返回新的模型 value；
 *  无可切换档位或已在端点返回 null。opts 与选择器一致（漫游传对端列表）。 */
export function stepModelEffort(
  agentKind: AgentKind,
  model: string,
  delta: number,
  source?: ModelOptions | null,
  isolatedDraft = false,
): string | null {
  if (!isSupportedAgentKind(agentKind)) return null;
  return stepEffort(model, modelOptionsOf(agentKind, false, source, true, model, isolatedDraft), delta);
}

/** 按最近使用（组内取该模型名下最近的一次）倒序，其次显示名（分组名再标签）忽略大小写排序；
 *  稳定，不改选项的 value。 */
export function sortModelOptions(
  options: SelectOption[],
  recent: Map<string, number> = recentModelRank(),
): SelectOption[] {
  const missing = Number.MAX_SAFE_INTEGER;
  const rankOf = (o: SelectOption) => recent.get(o.favoriteId ?? "") ?? missing;
  // 同一模型名的各家/各档共用一个名次，第一屏（模型名列表）才不会把同组拆散
  const groupRank = new Map<string, number>();
  for (const o of options) {
    const group = o.group ?? "";
    groupRank.set(group, Math.min(groupRank.get(group) ?? missing, rankOf(o)));
  }
  return options.slice().sort((a, b) => {
    const order = (groupRank.get(a.group ?? "") ?? missing) - (groupRank.get(b.group ?? "") ?? missing);
    if (order) return order;
    const g = (a.group ?? "").localeCompare(b.group ?? "", undefined, { sensitivity: "base", numeric: true });
    if (g) return g;
    return a.label.localeCompare(b.label, undefined, { sensitivity: "base", numeric: true });
  });
}

/** 把某后端的模型选项按一级分组（模型名）归拢，供原生 <select><optgroup> 使用（弹窗里不被 overflow 裁剪） */
export function groupedModelOptions(
  agentKind: AgentKind,
  source?: ModelOptions | null,
): { group: string; items: SelectOption[] }[] {
  const order: string[] = [];
  const map = new Map<string, SelectOption[]>();
  for (const o of modelOptionsOf(agentKind, false, source)) {
    const g = o.group ?? "其他";
    if (!map.has(g)) {
      map.set(g, []);
      order.push(g);
    }
    map.get(g)!.push(o);
  }
  return order.map((group) => ({ group, items: map.get(group)! }));
}

/** 单独的「模型（含后端）」下拉——与新会话完全一致的选择器。
 *  二级：模型名 → 供应商+模型全名，收藏置顶；同系列只留最高版本。
 *  思考强度在模型之后再多一级（不选则用默认强度）。多后端时值里仍编码 agentKind。 */
export function ModelPicker(props: {
  isolatedDraft?: boolean;
  agentKind: AgentKind;
  agentKinds?: AgentKind[];
  model: string;
  modelSource?: ModelOptionsSource;
  onPickModel: (agentKind: AgentKind, model: string) => void;
  title?: string;
  prefix?: string;
  portal?: boolean;
  /** 浮层水平对齐到最近的祖先容器（如 composer），见 SearchSelect.anchorTo */
  anchorTo?: string;
  /** 提供「默认」入口（value=""，如标题/分享模型的「跟随默认」）；仅单后端形态使用 */
  allowDefault?: boolean;
  /** 「默认」入口的显示名 */
  defaultLabel?: string;
  /** 显示模型收藏入口。 */
  favorites?: boolean;
  /** 运行中禁止手动切换模型 */
  disabled?: boolean;
  terminalMenus?: {
    items: TerminalMenuItem[];
    selectedId?: string;
    onPick: (id: string) => void;
  };
}) {
  const kinds = createMemo(() => (props.agentKinds ?? [props.agentKind]).filter(isSupportedAgentKind));
  // 调用方显式给出后端列表时，模型值里编码 agentKind 以便一次提交后端与模型。
  const merged = createMemo(() => props.agentKinds !== undefined);
  const sourceOf = (k: AgentKind) => props.modelSource?.(k);

  const modelOptions = createMemo<SelectOption[]>(() => {
    if (!merged()) {
      return modelOptionsOf(props.agentKind, false, sourceOf(props.agentKind), true, props.model, props.isolatedDraft);
    }
    return sortModelOptions(kinds().flatMap((k) => modelOptionsOf(k, true, sourceOf(k), true, props.model, props.isolatedDraft)));
  });

  const effectiveModel = createMemo(() => {
    // 允许「默认」时空值合法（跟随默认），未命中列表的旧值也原样保留显示
    if (props.allowDefault) return props.model ?? "";
    // 已有明确选择：即使暂不在列表也保留（用 fallbackLabel 显示友好名），避免中间态闪成第一项/Auto
    if (props.model) return props.model;
    return resolveAvailableModel(props.agentKind, "", sourceOf(props.agentKind));
  });

  const terminalOptions = createMemo<SelectOption[]>(() => props.terminalMenus?.items.map((item) => ({
    value: terminalValue(item.id),
    label: item.name.trim(),
    selectedLabel: `终端 · ${item.name.trim()}`,
    group: "终端",
    detail: item.mode && item.mode !== "command" ? terminalCliLabel(item.mode) : undefined,
  })) ?? []);
  const modelValue = createMemo(() => {
    const terminalId = props.terminalMenus?.selectedId;
    if (terminalId !== undefined) return terminalValue(terminalId);
    // allowDefault 时空值代表「默认/关闭」，保持 ""，避免触发器显示编码残片（如 "lyra:"）
    if (props.allowDefault && !effectiveModel()) return "";
    return merged() ? encodeModelValue(props.agentKind, effectiveModel()) : effectiveModel();
  });

  const onModelChange = (v: string) => {
    const terminals = props.terminalMenus;
    const preset = terminals?.items.find((item) => terminalValue(item.id) === v);
    if (terminals && preset) {
      terminals.onPick(preset.id);
      return;
    }
    if (!merged()) {
      if (v && !props.isolatedDraft) rememberModelPick(props.agentKind, v);
      props.onPickModel(props.agentKind, v);
      return;
    }
    if (!v && props.allowDefault) {
      // 「默认/关闭」入口：merged 模式下空值无需解码，直接提交空模型
      props.onPickModel(props.agentKind, "");
      return;
    }
    const decoded = decodeModelValue(v);
    if (!decoded) return;
    if (!props.isolatedDraft) rememberModelPick(decoded.agentKind, decoded.model);
    props.onPickModel(decoded.agentKind, decoded.model);
  };

  const loadLocalOptions = () => {
    if (props.modelSource) return;
    for (const kind of kinds()) void ensureModelOptions(kind);
  };

  const fallbackLabel = createMemo(() => {
    if (!isSupportedAgentKind(props.agentKind)) return `${agentLabel(props.agentKind)}${props.model ? ` / ${props.model}` : ""}`;
    if (props.modelSource) return undefined;
    const name = lastUsed.modelName(props.agentKind);
    return props.model && props.model === lastUsed.model(props.agentKind) && name ? name : undefined;
  });

  return (
    <SearchSelect
      prefix={props.prefix ?? "模型"}
      title={
        props.title ??
        (merged() ? "模型" : `模型（${agentLabel(props.agentKind)}）`)
      }
      value={modelValue()}
      options={[...terminalOptions(), ...modelOptions()]}
      onOpen={loadLocalOptions}
      onChange={onModelChange}
      fallbackLabel={props.terminalMenus?.selectedId !== undefined ? "终端菜单已移除" : fallbackLabel()}
      searchable
      wide
      portal={props.portal}
      anchorTo={props.anchorTo}
      allowDefault={props.allowDefault}
      defaultLabel={props.defaultLabel}
      favorites={props.favorites}
      disabled={props.disabled}
    />
  );
}

/** 会话模式 + 模型两个下拉。模型部分复用 ModelPicker（与新会话模型选择器一致）。 */
export function ConfigSelects(props: {
  agentKind: AgentKind;
  /** 可切换的后端列表（已启用）；提供后始终展示后端一级，再按需加载其模型 */
  agentKinds?: AgentKind[];
  model: string;
  /** 模型选项来源（漫游时用对端列表）；不传则用本机全局列表 */
  modelSource?: ModelOptionsSource;
  /** 一次性提交「后端 + 模型」；单后端时 agentKind 即当前后端 */
  onPickModel: (agentKind: AgentKind, model: string) => void;
  /** 浮层是否用 Portal 渲染到 body（在弹窗/受限容器里避免被裁剪） */
  portal?: boolean;
  /** 浮层水平对齐到最近的祖先容器（如 composer），见 SearchSelect.anchorTo */
  anchorTo?: string;
  /** 显示模型收藏入口。 */
  favorites?: boolean;
  /** 运行中禁止手动切换模型 */
  disabled?: boolean;
}) {
  return (
    <ModelPicker
      agentKind={props.agentKind}
      agentKinds={props.agentKinds}
      model={props.model}
      modelSource={props.modelSource}
      onPickModel={props.onPickModel}
      portal={props.portal}
      anchorTo={props.anchorTo}
      favorites={props.favorites}
      disabled={props.disabled}
    />
  );
}
