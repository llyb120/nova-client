// The CLI reports a display name in its status line and a slug in some turns.
export function matchesAgyModel(model: string, label: string): boolean {
  const key = (s: string) => s.toLowerCase().replace(/[^a-z0-9]/g, "");
  const expected = key(model), observed = key(label);
  return !!expected && observed.startsWith(expected) &&
    /^(?:minimal|low|medium|high|xhigh|max|ultra)?$/.test(observed.slice(expected.length));
}
