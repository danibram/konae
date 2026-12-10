import type { Database, SqlValue } from "sql.js";

export function tableInfo(db: Database, tableName: string) {
  return db.exec(`PRAGMA table_info(${quoteIdentifier(tableName)})`)[0]?.values ?? [];
}

export function tableColumnNames(db: Database, tableName: string) {
  return tableInfo(db, tableName).map((row) => String(row[1]));
}

export function* queryRows(db: Database, sql: string, params: SqlValue[]) {
  const statement = db.prepare(sql);
  try {
    statement.bind(params);
    while (statement.step()) yield statement.getAsObject();
  } finally {
    statement.free();
  }
}

export function quoteIdentifier(value: string): string {
  return `"${value.replaceAll('"', '""')}"`;
}
