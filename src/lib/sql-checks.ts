import type { RefusalCode } from "../kernel/refusal";
import { allocate, check, check_agent_limit, check_text, memory, release, release_text, release_tokens, scan } from "./sql-checks.generated.mjs";

export type SqlToken = (
  | { kind: "word"; text: string; depth: number }
  | { kind: "identifier"; text: string; depth: number }
  | { kind: "string"; depth: number }
  | { kind: "symbol"; text: string; depth: number }
) & {
  start: number;
  end: number;
};

const encoder = new TextEncoder();
const decoder = new TextDecoder();
const headerSize = Uint32Array.BYTES_PER_ELEMENT;
const recordSize = 5;
const statementEnd = 4;
const scanMode = { tokens: 0, statements: 1, pageColumns: 2, references: 3 } as const;

export function readSql<T>(sql: string, operation: (input: number, length: number) => number, read: (pointer: number, length: number) => T): T {
  const bytes = encoder.encode(sql);
  const input = allocate(bytes.length);
  try {
    new Uint8Array(memory.buffer, input + headerSize, bytes.length).set(bytes);
    const length = operation(input, bytes.length);
    return read(new DataView(memory.buffer).getUint32(input, true), length);
  } finally {
    release(input, bytes.length);
  }
}

const checkModes = { schema: 0, query: 1, mutation: 2, transform: 3, cron: 4, every: 5, daily: 6, searchDefinitions: 7 } as const;

export function readCheckedText(text: string, mode: keyof typeof checkModes): string | null {
  return readSql(text, (input, length) => check_text(input, length, checkModes[mode]), readTextResult);
}

const searchFieldsMode = 8;

export function validSearchIndexFields(fields: string[]): boolean {
  if (fields.some((field) => field.includes("\0"))) return false;
  return readSql(fields.join("\0"), (input, length) => check_text(input, length, searchFieldsMode), (_pointer, result) => Boolean(result));
}

const searchPredicateMode = 9;

export function matchesSearchPredicate(statement: string, position: number): boolean {
  return readSql(`${position}\0${statement}`, (input, length) => check_text(input, length, searchPredicateMode), (_pointer, result) => Boolean(result));
}

export function readActionDiagnostic(report: string | null, name: string) {
  if (report === null) return null;
  const separator = report.indexOf("\n");
  const code = report.slice(0, separator) as RefusalCode;
  const message = report.slice(separator + 1).replace(/^Action /, () => `Action ${name}`);
  return { code, message };
}

function readTextResult(pointer: number, length: number): string | null {
  if (length === 0) return null;
  try {
    return decoder.decode(new Uint8Array(memory.buffer, pointer, length));
  } finally {
    release_text(pointer, length);
  }
}

export function agentSqlHasBoundedLimit(sql: string): boolean {
  return readSql(sql, check_agent_limit, (_pointer, result) => Boolean(result));
}

export function unboundedQueryReason(sql: string): string | null {
  return readSql(sql, check, (pointer, length) =>
    length === 0 ? null : decoder.decode(new Uint8Array(memory.buffer, pointer, length)));
}

export function sqlTokens(sql: string): SqlToken[] {
  return readTokens(sql)[0] ?? [];
}

export function sqlStatementTokens(sql: string): SqlToken[][] {
  return readTokens(sql, scanMode.statements);
}

export function referencedSqlNames(sql: string) {
  return readTokens(sql, scanMode.references)[0] ?? [];
}

export function selectedPageColumns(sql: string): Set<string> | null {
  const [columns] = readTokens(sql, scanMode.pageColumns);
  return columns ? new Set(columns.flatMap(token => "text" in token ? [token.text.toLowerCase()] : [])) : null;
}

function readTokens(sql: string, mode: number = scanMode.tokens): SqlToken[][] {
  return readSql(sql, (input, length) => scan(input, length, mode), (pointer, count) => {
    try {
      const records = new Uint32Array(memory.buffer, pointer, count * recordSize);
      // Rust counts Unicode scalars. Editor selections use UTF-16 offsets.
      const offsets = [0];
      let cursor = 0;
      for (const point of sql) {
        cursor += point.length;
        offsets.push(cursor);
      }
      const statements: SqlToken[][] = [];
      let tokens: SqlToken[] = [];
      for (let offset = 0; offset < records.length; offset += recordSize) {
        const [kind, depth, from, to, bodyEnd] = records.subarray(offset, offset + recordSize);
        const start = offsets[from];
        const end = offsets[to];
        if (kind === statementEnd) {
          statements.push(tokens);
          tokens = [];
        } else if (kind === 2) {
          tokens.push({ kind: "string", depth, start, end });
        } else if (kind === 1) {
          const quote = sql[start];
          const raw = sql.slice(start + 1, offsets[bodyEnd]);
          const text = quote === "[" ? raw : raw.replaceAll(quote + quote, quote);
          tokens.push({ kind: "identifier", text, depth, start, end });
        } else {
          tokens.push({ kind: kind === 0 ? "word" : "symbol", text: sql.slice(start, end), depth, start, end });
        }
      }
      if (tokens.length > 0) statements.push(tokens);
      return statements;
    } finally {
      release_tokens(pointer, count);
    }
  });
}
