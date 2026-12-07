import { allocate, check, memory, release, release_tokens, scan } from "./sql-checks.generated.mjs";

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
const scanMode = { tokens: 0, statements: 1, pageColumns: 2 } as const;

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
