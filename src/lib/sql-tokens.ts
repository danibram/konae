import type { SqlToken } from "./sql-checks";
export { sqlTokens, sqlStatementTokens, type SqlToken } from "./sql-checks";

export function sqlWordsOf(tokens: SqlToken[]): string[] {
  return tokens.flatMap((token) => token.kind === "word" ? [token.text.toUpperCase()] : []);
}
