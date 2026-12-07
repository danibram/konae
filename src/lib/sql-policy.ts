import { check_action, check_schema, check_transform, memory, release_text } from "./sql-checks.generated.mjs";
import { readSql } from "./sql-checks";
import type { RefusalCode } from "../kernel/refusal";

const decoder = new TextDecoder();

function readDiagnostic(pointer: number, length: number): string | null {
  if (length === 0) return null;
  try {
    return decoder.decode(new Uint8Array(memory.buffer, pointer, length));
  } finally {
    release_text(pointer, length);
  }
}

export function checkActionSql(name: string, kind: "query" | "mutation", statement: string) {
  const report = readSql(statement, (pointer, length) => check_action(pointer, length, Number(kind === "mutation")), readDiagnostic);
  if (report === null) return null;
  const separator = report.indexOf("\n");
  const code = report.slice(0, separator) as RefusalCode;
  const message = report.slice(separator + 1).replace(/^Action /, () => `Action ${name}`);
  return { code, message };
}

export function checkSchemaSql(source: string): string | null {
  const loneSurrogates = /[\ud800-\udfff]/gu;
  if (!loneSurrogates.test(source)) return readSql(source, check_schema, readDiagnostic);

  // UTF-8 cannot round-trip lone surrogates in the text of a refusal.
  const marker = "\ue000";
  const escaped = "\ue001";
  const encoded = source.replace(/[\ue000\ud800-\udfff]/gu, char =>
    marker + (char === marker ? escaped : char.charCodeAt(0)));
  const diagnostic = readSql(encoded, check_schema, readDiagnostic);
  return diagnostic?.replaceAll(/\ue000(\ue001|\d{5})/g, (_, value) =>
    value === escaped ? marker : String.fromCharCode(Number(value))) ?? null;
}

export function checkTransformWords(words: string[]): string | null {
  // NUL separates the words. A NUL inside a word cannot match a SQL keyword.
  return readSql(words.map(word => word.replaceAll("\0", "\ufffd")).join("\0"), check_transform, readDiagnostic);
}
