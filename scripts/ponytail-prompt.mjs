/** 与 Lyra 的 Ponytail 规则保持一致，仅附加所选档位的指令。 */
export const PONYTAIL_RULES = "Ponytail：用最小的完整改动解决问题。先查受影响的调用方、测试和配置，修复共同根因。优先复用项目惯例、平台能力和现有依赖，避免无用抽象和额外功能。保留校验、错误处理、数据安全、无障碍及硬件校准。非平凡逻辑留一个小测试或自检，必要的捷径注明限制和升级条件。";
export const PONYTAIL_LITE = "按要求实现，若有更简单的方案，简述后由用户选择。";
export const PONYTAIL_ULTRA = "实现前指出需求中过度设计的部分，说明精简建议。";

function ponytailLevel(env) {
  const mode = env.NOVA_PONYTAIL;
  if (mode === "0" || mode === "off") return "off";
  return mode === "lite" || mode === "ultra" ? mode : "full";
}

/** 默认开启；NOVA_PONYTAIL=0/off 显式关闭。 */
export function ponytailEnabled(env = process.env) {
  return ponytailLevel(env) !== "off";
}

/** 开启时返回对应强度的 ponytail 规则文本，否则空串；旧值 1 按 full 处理。 */
export function ponytailPrompt(env = process.env) {
  const level = ponytailLevel(env);
  if (level === "off") return "";
  const extra = level === "lite" ? PONYTAIL_LITE : level === "ultra" ? PONYTAIL_ULTRA : "";
  return extra ? `${PONYTAIL_RULES}\n\n${extra}` : PONYTAIL_RULES;
}
