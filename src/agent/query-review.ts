import { encodeHex } from "../lib/bytes";

type Row = Record<string, string | number | null>;

export type QueryReview = {
  source: "Test rows" | "Live app" | "Live app verification";
  statement: string;
  columns: string[];
  rows: Row[];
  error?: string;
};

export type QuerySelection = { rows: number[]; columns: string[] };
export type ReviewQuery = (review: QueryReview, signal?: AbortSignal) => Promise<QuerySelection | null>;

export const maxSharedCharacters = 20_000;

export function queryReview(source: QueryReview["source"], statement: string, result: unknown, browse = false): QueryReview {
  const { rows, columns } = result as { rows: Record<string, unknown>[]; columns?: string[] };
  const records = rows.map(row => {
    const values = browse ? row.values as Record<string, unknown> : row;
    return Object.fromEntries(Object.entries(values).map(([name, value]) => {
      if (value instanceof Uint8Array) return [name, encodeHex(value)];
      if (value === null || typeof value === "number" || typeof value === "string") return [name, value];
      throw new Error("Unsupported SQLite value.");
    }));
  });
  const keys = !browse && columns ? [...new Set(columns)] : Object.keys(records[0] ?? {});
  return { source, statement, columns: keys, rows: records };
}

export function sharedRows(review: QueryReview, selection: QuerySelection | null) {
  if (!selection || review.error) return null;
  const rows = new Set(selection.rows);
  const columns = new Set(selection.columns);
  const names = review.columns.filter(name => columns.has(name));
  if (!names.length || !rows.size) return null;
  const selected = review.rows.filter((_, index) => rows.has(index))
    .map(row => Object.fromEntries(names.map(name => [name, row[name]])));
  if (!selected.length) return null;
  return { rows: selected };
}
