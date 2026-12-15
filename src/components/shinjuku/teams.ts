export const teams = [
  {
    id: "deepseek",
    model: "DeepSeek",
    partner: "梁文锋",
    hero: "鲸鱼娘",
    skill: "无量鲸海",
    tone: "#5de1ff",
    deep: "#0d81bb",
    poster: "whale",
    act: "壹",
    place: "西口 · 雨夜街口",
    scene: "雨夜接应",
    cue: "「踩稳了，我送你上去。」",
    quote: "「嘘，别把服务器吵醒了。」",
  },
  {
    id: "claude",
    model: "Claude",
    partner: "达里奥",
    hero: "大小姐",
    skill: "赤书敕令",
    tone: "#ffac69",
    deep: "#cb461d",
    poster: "seal",
    act: "贰",
    place: "南口 · 落日长街",
    scene: "封号斗罗",
    cue: "「第九环，开！大小姐，落印。」",
    quote: "「封号斗罗，印下留人！」",
  },
  {
    id: "gpt",
    model: "GPT",
    partner: "山姆·奥特曼",
    hero: "龙娘",
    skill: "万象龙庭",
    tone: "#d3abff",
    deep: "#8343dc",
    poster: "dragon",
    act: "叁",
    place: "西新宿 · 高层天台",
    scene: "核爆余震",
    cue: "「就加一张卡，能有多大动静？」",
    quote: "「先别扶我，地球还在转。」",
  },
  {
    id: "qwen",
    model: "Qwen",
    partner: "林俊旸",
    hero: "千问大小姐",
    skill: "千山问道",
    tone: "#72ebdc",
    deep: "#098e84",
    poster: "crane",
    act: "肆",
    place: "御苑 · 莲池",
    scene: "掌心渡鹤",
    cue: "「风向交给我，你只管开扇。」",
    quote: "「纸鹤还你，下一问换我来。」",
  },
  {
    id: "minimax",
    model: "MiniMax",
    partner: "闫俊杰",
    hero: "海螺导演",
    skill: "无限片场",
    tone: "#ff96b7",
    deep: "#d94466",
    poster: "twins",
    act: "伍",
    place: "大久保 · 高架线",
    scene: "收镜打板",
    cue: "「我来拉焦，你尽管跳！」",
    quote: "「过！这条不许剪。」",
  },
  {
    id: "gemini",
    model: "Gemini",
    partner: "哈萨比斯",
    hero: "双星猫娘",
    skill: "双星同调",
    tone: "#92afff",
    deep: "#4858c7",
    poster: "twins",
    act: "陆",
    place: "都厅前 · 双塔",
    scene: "黑白对弈",
    cue: "「黑子归我，最后一手交给你。」",
    quote: "「第三十七手，落在星星上。」",
  },
] as const;
export type Team = (typeof teams)[number];

// Lyra 的值通常是 provider/model/variant/effort。优先认型号，再看显示名，
// 最后才用供应商或 CLI 兜底，避免把 openai/claude-sonnet 认成 GPT。
function identify(value: string) {
  const key = value.toLowerCase().replace(/[ _-]/g, "");
  if (/deepseek|深度求索|^ds(?:r1|v[34])/.test(key)) return teams[0];
  if (/claude|sonnet|opus|haiku|克劳德/.test(key)) return teams[1];
  if (/qwen|qwq|通义|千问/.test(key)) return teams[3];
  if (/minimax|^abab|海螺/.test(key)) return teams[4];
  if (/gemini|双子座/.test(key)) return teams[5];
  if (/gpt|codex|^o[134](?:mini|pro|$)/.test(key)) return teams[2];
  if (key === "openai") return teams[2];
  if (key === "anthropic") return teams[1];
  if (key === "google") return teams[5];
}

export function teamFor(model: string, label = "", backend = ""): Team | undefined {
  const parts = model.split("/variant/")[0].split(/[/:]/);
  return (
    identify(parts.pop()!) ??
    identify(label.split(" / ").at(-1)!) ??
    identify(parts.at(-1) ?? "") ??
    identify(backend)
  );
}
