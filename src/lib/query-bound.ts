import type { SqlToken } from "./sql-tokens";

export { unboundedQueryReason } from "./sql-checks";

export function limitIndex(top: SqlToken[]): number {
  return top.findIndex((token, index) => {
    const previous = top[index - 1];
    const parameter = previous?.kind === "symbol" && [":", "@", "$"].includes(previous.text);
    return token.kind === "word" && token.depth === 0 && token.text.toUpperCase() === "LIMIT" && !parameter;
  });
}
