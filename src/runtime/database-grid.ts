import { sqlText } from "../lib/sql-literal";
import type { SqlValue } from "sql.js";
import { quoteIdentifier } from "./preview-sqlite";

export type RowFilter = {
  column: string;
  operator: "contains" | "=" | "!=" | "<" | ">" | "<=" | ">=" | "isNull" | "notNull";
  value: string;
};

export type BrowseOptions = {
  page?: number;
  pageSize?: number;
  sortColumn?: string;
  sortDirection?: "ASC" | "DESC";
  filter?: RowFilter;
};

export type CellEdit = {
  rowId: number;
  columnName: string;
  expected: SqlValue;
  value: string | null;
};

type TypedColumn = { name: string; type: string; notNull: boolean; primaryKey: boolean; defaultValue: unknown };

export function numberProblem(column: Pick<TypedColumn, "name" | "type">, value: unknown): string {
  if (typeof value !== "string" || !/INT|REAL|FLOA|DOUB/i.test(column.type)) return "";
  return value.trim() !== "" && Number.isFinite(Number(value)) ? "" : `${column.name} takes a number.`;
}

export function insertProblem(columns: TypedColumn[], values: Record<string, unknown>): string {
  const missing = columns.filter((column) => column.notNull && !column.primaryKey && column.defaultValue === null && values[column.name] === undefined);
  if (missing.length) return `Fill in ${missing.map((column) => column.name).join(", ")}.`;
  return columns.map((column) => numberProblem(column, values[column.name])).find(Boolean) ?? "";
}

function predicate(filter: RowFilter, params?: string[]) {
  const name = quoteIdentifier(filter.column);
  if (filter.operator === "isNull") return name + " IS NULL";
  if (filter.operator === "notNull") return name + " IS NOT NULL";
  params?.push(filter.value);
  const value = params ? "?" : sqlText(filter.value);
  if (filter.operator === "contains") return `instr(lower(CAST(${name} AS TEXT)), lower(${value})) > 0`;
  if (!["=", "!=", "<", ">", "<=", ">="].includes(filter.operator)) throw new Error("Unknown filter operator.");
  return `${name} ${filter.operator} ${value}`;
}

export function gridQuery(table: string, options: BrowseOptions, params?: string[]) {
  const {filter, sortColumn, sortDirection, page = 0, pageSize = 50} = options;
  const from = "FROM " + quoteIdentifier(table) + (filter ? "\nWHERE " + predicate(filter, params) : "");
  const sort = sortColumn ? quoteIdentifier(sortColumn) + (sortDirection === "DESC" ? " DESC" : " ASC") + ", " : "";
  const order = "ORDER BY " + sort + "rowid";
  return { from, order, sql: `SELECT *\n${from}\n${order}\nLIMIT ${pageSize}${page ? " OFFSET " + page * pageSize : ""};` };
}

function csvField(value: SqlValue) {
  if (value === null) return "";
  const text = typeof value === "string" && /^\s*[=+@-]/.test(value) ? "'" + value : String(value);
  return '"' + text.replaceAll('"', '""') + '"';
}

export function csvRows(columns: string[], rows: Record<string, SqlValue>[], header = true) {
  const lines = header ? [columns.map(csvField).join(",")] : [];
  for (const row of rows) lines.push(columns.map(key => csvField(row[key])).join(","));
  return lines.join("\r\n") + "\r\n";
}
