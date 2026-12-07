import { sqlTokens, type SqlToken } from "./sql-checks";

export { sqlTokens, type SqlToken };

export function sqlWordsOf(tokens: SqlToken[]): string[] {
  return tokens.flatMap((token) => token.kind === "word" ? [token.text.toUpperCase()] : []);
}

export function sqlStatementTokens(sql: string): SqlToken[][] {
  const statements: SqlToken[][] = [];
  let current: SqlToken[] = [];
  let triggerBody = false;
  let openCases = 0;
  for (const token of sqlTokens(sql)) {
    if (token.kind === "word") {
      const word = token.text.toUpperCase();
      if (word === "BEGIN" && !triggerBody && isTrigger(current)) triggerBody = true;
      else if (word === "CASE" && triggerBody) openCases += 1;
      else if (word === "END" && triggerBody) {
        if (openCases > 0) openCases -= 1;
        else triggerBody = false;
      }
    }
    if (token.kind === "symbol" && token.text === ";" && !triggerBody) {
      if (current.length > 0) statements.push(current);
      current = [];
      continue;
    }
    current.push(token);
  }
  if (current.length > 0) statements.push(current);
  return statements;
}

function isTrigger(tokens: SqlToken[]): boolean {
  const words = sqlWordsOf(tokens);
  return words[0] === "CREATE" && words.slice(1, 4).includes("TRIGGER");
}
