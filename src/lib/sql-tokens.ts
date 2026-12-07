import type { SqlToken } from "./sql-checks";
export { sqlTokens, sqlStatementTokens, type SqlToken } from "./sql-checks";

export function sqlWordsOf(tokens: SqlToken[]): string[] {
  return tokens.flatMap((token) => token.kind === "word" ? [token.text.toUpperCase()] : []);
}

export function splitTopLevelCommas(tokens: SqlToken[], depth: number): SqlToken[][] {
  const parts: SqlToken[][] = [[]];
  for (const token of tokens) {
    if (token.depth < depth) break;
    if (token.depth === depth && token.kind === "symbol" && token.text === ",") { parts.push([]); continue; }
    parts[parts.length - 1].push(token);
  }
  return parts;
}
