import { checkActionSql } from "../lib/sql-policy";
import { refusal } from "./refusal";

export function assertActionStatement(name: string, kind: "query" | "mutation", statement: string) {
  const refused = checkActionSql(name, kind, statement);
  if (refused) throw refusal(refused.code, refused.message);
}
