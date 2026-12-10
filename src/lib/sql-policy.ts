import { readActionDiagnostic, readCheckedText } from "./sql-checks";

export function checkActionSql(name: string, kind: "query" | "mutation", statement: string) {
  return readActionDiagnostic(readCheckedText(statement, kind), name);
}

export function checkSchemaSql(source: string): string | null {
  const loneSurrogates = /[\ud800-\udfff]/gu;
  if (!loneSurrogates.test(source)) return readCheckedText(source, "schema");

  // UTF-8 cannot round-trip lone surrogates in the text of a refusal.
  const marker = "\ue000";
  const escaped = "\ue001";
  const encoded = source.replace(/[\ue000\ud800-\udfff]/gu, char =>
    marker + (char === marker ? escaped : char.charCodeAt(0)));
  const diagnostic = readCheckedText(encoded, "schema");
  return diagnostic?.replaceAll(/\ue000(\ue001|\d{5})/g, (_, value) =>
    value === escaped ? marker : String.fromCharCode(Number(value))) ?? null;
}

export function checkTransformWords(words: string[]): string | null {
  // NUL separates the words. A NUL inside a word cannot match a SQL keyword.
  return readCheckedText(words.map(word => word.replaceAll("\0", "\ufffd")).join("\0"), "transform");
}
