import { isRecord } from "../lib/records";
import type { Database } from "sql.js";
import { matchesSearchPredicate } from "../lib/sql-checks";
import { refusal } from "./refusal";

export type SearchDeclaration = { table: string; columns: string[]; input: string };
export const previewSearchUnavailable = "The editor preview does not run full-text searches. Test search actions with konae dev or on a Deployment.";

function identifier(value: unknown): value is string {
  return typeof value === "string" && /^[a-z][a-z0-9_]{0,62}$/.test(value);
}

export function readSearch(name: string, value: unknown, statement: string, bindings: readonly {
  source: string;
  key?: string;
  type?: string;
  nullable?: boolean;
}[]): SearchDeclaration | undefined {
  if (value === undefined || value === null) return;
  const invalid = () => refusal("search.declaration", `Action ${name} search must name an app table, one to eight distinct text columns, and one non-null string input binding.`);
  if (!isRecord(value) || Object.keys(value).length !== 3
    || !identifier(value.table) || value.table.startsWith("sqlite_")
    || !Array.isArray(value.columns) || value.columns.length < 1 || value.columns.length > 8
    || !value.columns.every(identifier) || new Set(value.columns).size !== value.columns.length
    || typeof value.input !== "string") {
    throw invalid();
  }
  const { table, columns, input } = value;
  const inputs = bindings.flatMap((binding, index) => binding.source === "input" && binding.key === input ? [{ binding, index }] : []);
  const binding = inputs[0];
  if (inputs.length !== 1 || binding.binding.type !== "string" || binding.binding.nullable) throw invalid();
  const position = binding.index + 1;
  if (!matchesSearchPredicate(statement, position)) {
    throw refusal("search.predicate", `Action ${name} must use numbered bindings and use search input ?${position} once in id IN (SELECT value FROM json_each(?${position})).`);
  }
  return { table, columns, input };
}

export function checkSearchSchema(db: Database, name: string, search: SearchDeclaration) {
  const table = db.exec("SELECT 1 FROM pragma_table_list WHERE schema = 'main' AND type = 'table' AND name = ?1 COLLATE NOCASE", [search.table]);
  const columns = db.exec("SELECT name, type, pk FROM pragma_table_info(?1)", [search.table])[0]?.values ?? [];
  const key = columns.filter((row) => row[2] !== 0);
  if (!table[0]?.values.length || key.length !== 1 || String(key[0][0]).toLowerCase() !== "id" || String(key[0][1]).toUpperCase() !== "INTEGER"
    || search.columns.some((column) => !columns.some((row) => String(row[0]).toLowerCase() === column && String(row[1]).toUpperCase() === "TEXT"))) {
    throw refusal("search.schema", `Action ${name} search requires table ${search.table} with id as its INTEGER primary key and TEXT columns ${search.columns.join(", ")}.`);
  }
}
