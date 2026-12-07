import { quoteIdentifier } from "../runtime/preview-sqlite";
import type { Database } from "sql.js";
import { sqlTokens } from "../lib/sql-tokens";
import { checkModuleChange } from "../lib/module-state";
import { refusal } from "./refusal";

export const SEARCH_FILE = "search.json";
const prefix = "__konae_fts_";
const identifier = /^[a-z][a-z0-9_]{0,47}$/;
const shadowSuffix = /_(config|content|data|docsize|idx)$/;

type Index = { table: string; key: string; columns: string[] };

const invalid = (message: string) => refusal("search.invalid", message);
const invalidDocument = "search.json must declare version 1 and an indexes object of tables, keys and columns.";

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function sqlName(value: unknown): value is string {
  return typeof value === "string" && identifier.test(value);
}

export function parseSearch(source: string | undefined): Map<string, Index> {
  const indexes = new Map<string, Index>();
  if (source === undefined) return indexes;
  if (new TextEncoder().encode(source).length > 65_536) throw invalid("search.json exceeds 65536 bytes.");
  let document: unknown;
  try { document = JSON.parse(source); } catch { throw invalid(invalidDocument); }
  if (!record(document) || document.version !== 1 || !record(document.indexes) || Object.keys(document).length !== 2) throw invalid(invalidDocument);
  const names = Object.keys(document.indexes).sort();
  if (names.length > 32) throw invalid("search.json may declare at most 32 indexes.");
  const tables = new Set<string>();
  for (const name of names) {
    const index = document.indexes[name];
    if (!record(index) || Object.keys(index).length !== 3 || typeof index.table !== "string" || typeof index.key !== "string"
      || !Array.isArray(index.columns) || !index.columns.every((column): column is string => typeof column === "string")) throw invalid(invalidDocument);
    const columns = index.columns;
    if (!sqlName(name) || name.includes("__") || !sqlName(index.table) || !sqlName(index.key)
      || !columns.length || columns.length > 16 || columns.some((column) => !sqlName(column) || column === "rowid" || column === "rank")
      || new Set(columns).size !== columns.length) {
      throw invalid(`Search index ${name} must name a table, an integer key and 1 to 16 distinct columns using lowercase SQL identifiers.`);
    }
    if (tables.has(index.table)) throw invalid(`search.json declares more than one index for table ${index.table}.`);
    if (shadowSuffix.test(name)) throw invalid(`Search index ${name} uses a reserved suffix.`);
    tables.add(index.table);
    indexes.set(name, { table: index.table, key: index.key, columns });
  }
  return indexes;
}

const relationKeywords = new Set(["FROM", "JOIN", "UPDATE", "INTO", "TABLE"]);
const endOfRelations = new Set(["SELECT", "WHERE", "GROUP", "HAVING", "ORDER", "LIMIT", "RETURNING", "UNION", "INTERSECT", "EXCEPT"]);
const conflictModifiers = new Set(["ROLLBACK", "ABORT", "FAIL", "IGNORE", "REPLACE"]);

export function searchReferences(statement: string): string[] {
  const tokens = sqlTokens(statement);
  const from = new Map<number, boolean>();
  const names = new Set<string>();
  for (const [at, token] of tokens.entries()) {
    const previous = tokens[at - 1];
    const beforePrevious = tokens[at - 2];
    if (token.kind === "word") {
      const word = token.text.toUpperCase();
      if (word === "FROM" || word === "JOIN") from.set(token.depth, true);
      else if (endOfRelations.has(word)) from.set(token.depth, false);
    }
    if (token.kind === "symbol") continue;
    const mayNameRelation = previous?.kind === "word" && relationKeywords.has(previous.text.toUpperCase())
      || previous?.kind === "word" && conflictModifiers.has(previous.text.toUpperCase()) && beforePrevious?.kind === "word" && beforePrevious.text.toUpperCase() === "OR"
      || previous?.kind === "symbol" && (previous.text === "." || previous.text === "," && from.get(token.depth));
    if (token.kind === "string" && !mayNameRelation) continue;
    const name = token.kind === "string"
      ? statement.slice(token.start + 1, token.end - 1).replaceAll("''", "'").toLowerCase()
      : token.text.toLowerCase();
    if (name.startsWith(prefix)) names.add(name);
  }
  return [...names].sort();
}

export function checkSearchStatement(name: string, kind: string, statement: string) {
  if (searchReferences(statement).some((object) => {
    const index = object.slice(prefix.length);
    return kind !== "query" || !sqlName(index) || index.includes("__") || shadowSuffix.test(index);
  })) throw invalid(`Action ${name} can only read a declared search index from a query.`);
}

export function checkSearchActions(indexes: Map<string, Index>, actions: Record<string, { statement: string }>, enabled: boolean) {
  for (const name of Object.keys(actions).sort()) {
    for (const object of searchReferences(actions[name].statement)) {
      const index = object.slice(prefix.length);
      if (!indexes.has(index)) throw invalid(`Action ${name} names search index ${index}, which search.json does not declare.`);
      if (!enabled) {
        const denied = checkModuleChange({ rule: "on", module: "search", state: { on: false } });
        if (denied) throw refusal("module.off", denied.message);
      }
    }
  }
}

export function removeSearch(db: Database) {
  const rows = db.exec("SELECT name FROM pragma_table_list WHERE schema='main' AND type='virtual' AND name GLOB '__konae_fts_*'")[0]?.values ?? [];
  for (const [name] of rows) {
    if (typeof name !== "string") continue;
    for (const event of ["insert", "delete", "update"]) db.run(`DROP TRIGGER IF EXISTS ${quoteIdentifier(`${name}__${event}`)}`);
    db.run(`DROP TABLE ${quoteIdentifier(name)}`);
  }
}

export function installSearch(db: Database, indexes: Map<string, Index>, enabled: boolean) {
  for (const [name, { table, key, columns }] of indexes) {
    const primaryKey = db.exec(
      `SELECT EXISTS(SELECT 1 FROM pragma_table_list WHERE schema='main' AND name=?1 COLLATE NOCASE AND type='table' AND wr=0)
       AND EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2 COLLATE NOCASE AND upper(type)='INTEGER' AND pk=1)
       AND NOT EXISTS(SELECT 1 FROM pragma_index_list(?1) WHERE origin='pk')`, [table, key],
    )[0]?.values[0]?.[0];
    if (!primaryKey) throw invalid(`Search index ${name} needs ${table}.${key} to be an INTEGER PRIMARY KEY in a rowid table.`);
    for (const column of columns) {
      if (!db.exec("SELECT EXISTS(SELECT 1 FROM pragma_table_xinfo(?1) WHERE name=?2 COLLATE NOCASE AND hidden=0)", [table, column])[0]?.values[0]?.[0]) {
        throw invalid(`Search index ${name} names missing column ${table}.${column}.`);
      }
    }
    if (!enabled) continue;
    const objects = searchIndexObjects(name, { table, key, columns });
    for (const { definition } of objects) db.run(definition);
    const object = quoteIdentifier(objects[0].name);
    db.run(`INSERT INTO ${object}(${object}) VALUES('rebuild')`);
  }
}

export function searchIndexObjects(name: string, { table, key, columns }: Index) {
  const indexName = prefix + name;
  const index = quoteIdentifier(indexName);
  const fields = columns.map(quoteIdentifier).join(", ");
  const values = (recordName: string) => columns.map((column) => `${recordName}.${quoteIdentifier(column)}`).join(", ");
  const insert = `INSERT INTO ${index}(rowid, ${fields}) VALUES(new.${quoteIdentifier(key)}, ${values("new")});`;
  const deleteOld = `INSERT INTO ${index}(${index}, rowid, ${fields}) VALUES('delete', old.${quoteIdentifier(key)}, ${values("old")});`;
  const trigger = (event: string, body: string) => {
    const name = `${indexName}__${event}`;
    return { name, definition: `CREATE TRIGGER ${quoteIdentifier(name)} AFTER ${event.toUpperCase()} ON ${quoteIdentifier(table)} BEGIN ${body} END` };
  };
  return [
    { name: indexName, definition: `CREATE VIRTUAL TABLE ${index} USING fts5(${fields}, content='${table}', content_rowid='${key}', tokenize='unicode61 remove_diacritics 2')` },
    trigger("insert", insert),
    trigger("delete", deleteOld),
    trigger("update", `${deleteOld} ${insert}`),
  ] as const;
}

export function previewSearchSource(project: {
  files: Record<string, string>;
  modules?: Record<string, { on: boolean }>;
}): string | undefined {
  return project.modules?.search?.on === false ? undefined : project.files[SEARCH_FILE];
}

export type SearchTable = Index & { index: string };

export function searchableTables(db: Database): SearchTable[] {
  const rows = db.exec(
    `SELECT lower(t.name), lower(c.name), lower(k.name)
     FROM pragma_table_list t
     JOIN pragma_table_info(t.name) k ON k.pk=1 AND upper(k.type)='INTEGER'
     JOIN pragma_table_xinfo(t.name) c ON c.hidden=0
     WHERE t.schema='main' AND t.type='table' AND t.wr=0
       AND NOT EXISTS(SELECT 1 FROM pragma_index_list(t.name) WHERE origin='pk')
     ORDER BY t.name, c.cid`,
  )[0]?.values ?? [];
  const tables = new Map<string, SearchTable>();
  for (const [table, column, key] of rows) {
    if (!sqlName(table) || !sqlName(key) || !sqlName(column) || column === "rank" || column === "rowid") continue;
    const index = shadowSuffix.test(table) ? `${table}_fts` : table;
    if (!sqlName(index) || index.includes("__")) continue;
    const current = tables.get(table);
    if (current) current.columns.push(column);
    else tables.set(table, { index, table, key, columns: [column] });
  }
  return [...tables.values()];
}
