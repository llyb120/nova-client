import type { ModelOptions } from "./types";

export type AgyChoice = { value: string; name?: string };
export const agyKey = (s: string) => s.toLowerCase().replace(/[^\p{L}\p{N}]/gu, "");
export const agyLevels = (source?: ModelOptions | null) =>
  source?.configOptions?.find(o => o.id === "thought_level")?.options ?? [];

// Preserve the CLI's mapping between opaque IDs and display names. A shared
// display name or an arbitrary suffix is not proof that the right model ran.
export function agyModelFromLabel(label: string, source?: ModelOptions | null, fallbackId?: string): string | undefined {
  const actual = agyKey(label);
  if (!actual) return;
  const options = source?.configOptions?.find(o => o.id === "model")?.options ?? [];
  if (options.some(o => o.value === label)) return label;
  const levels = agyLevels(source).flatMap(o => [o.value, o.name]).filter(Boolean).map(agyKey);
  const matches = (o: AgyChoice) => [o.value, o.name].some(raw => {
    if (!raw) return false;
    const key = agyKey(raw);
    return key === actual || (!!key && actual.startsWith(key) && levels.includes(actual.slice(key.length)));
  });
  const ids = new Set(options.filter(matches).map(o => o.value));
  if (fallbackId && matches({value: fallbackId})) ids.add(fallbackId);
  return ids.size === 1 ? ids.values().next().value : undefined;
}

export function matchesAgyModel(model: string, label: string, source?: ModelOptions | null) {
  return model === agyModelFromLabel(label, source, model);
}

// Use IDs and names from the live catalog. Short forms can be a word or
// several adjacent words, regardless of the provider's word order.
export function agyAliases(option: AgyChoice, levels: readonly AgyChoice[]) {
  const aliases = new Set<string>([option.value]);
  const strengths = new Set(levels.flatMap(l => [l.name || "", l.value]).map(agyKey));
  for (const raw of [option.value, option.name]) {
    if (!raw) continue;
    aliases.add(raw);
    const words = raw.match(/[\p{L}\p{N}]+/gu) ?? [];
    for (let i = 0; i < words.length; i++) {
      if (!/\p{L}/u.test(words[i]) || strengths.has(agyKey(words[i]))) continue;
      for (let end = i + 1; end <= words.length; end++) {
        const phrase = words.slice(i, end);
        if (phrase.length === 1 && words[i].length < 2) continue;
        aliases.add(phrase.join(" "));
        aliases.add(phrase.join("-"));
      }
    }
  }
  return aliases;
}

// Prefer the last confirmed or selected strength only when candidates are
// variants of a single model. Never use a version number as a strength.
export function sameAgyLevel(options: AgyChoice[], current: AgyChoice, levels: readonly AgyChoice[]) {
  const variant = (o: AgyChoice) => {
    for (const raw of [o.name, o.value]) {
      if (!raw) continue;
      const tail = raw.match(/\(([^()]+)\)$|[\s_:/-]([^\s_:/-]+)$/);
      if (!tail) continue;
      const token = agyKey(tail[1] || tail[2]);
      const match = levels.find(l => [l.value,l.name].some(s => s && agyKey(s) === token));
      if (match) return { base: agyKey(raw.slice(0, tail.index)), level: match.value };
    }
    return undefined;
  };
  const prior = variant(current);
  if (!prior) return;
  const variants = options.map(variant);
  if (!variants[0]?.base || variants.some(v => v?.base !== variants[0]?.base)) return;
  const aligned = options.filter((_, i) => variants[i]?.level === prior.level);
  return aligned.length === 1 ? aligned[0].value : undefined;
}
