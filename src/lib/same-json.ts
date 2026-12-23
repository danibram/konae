export function sameJson(left: unknown, right: unknown): boolean {
  if (Object.is(left, right)) return true;
  if (typeof left !== "object" || typeof right !== "object" || left === null || right === null || Array.isArray(left) !== Array.isArray(right)) return false;
  const [before, after] = [left as Record<string, unknown>, right as Record<string, unknown>];
  const keys = Object.keys(before);
  return keys.length === Object.keys(after).length && keys.every((key) => key in after && sameJson(before[key], after[key]));
}
