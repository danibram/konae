import { useState } from "react";
import { parseSearch, searchableTables, type SearchTable } from "../kernel/search-index";
import { Button, Field, LoadingBlock, Select } from "./ui";

type Props = {
  schema: string;
  source?: string;
  onSave: (source: string) => void;
};

export function SearchIndexSettings({ schema, source, onSave }: Props) {
  const [tables, setTables] = useState<SearchTable[] | null>(null);
  const [editing, setEditing] = useState(false);
  const [error, setError] = useState("");
  const [tableName, setTableName] = useState("");
  const [indexes, setIndexes] = useState<ReturnType<typeof parseSearch>>(new Map());
  const table = tables?.find((candidate) => candidate.table === tableName);
  const existing = [...indexes].find(([, index]) => index.table === tableName);

  const open = async () => {
    setError("");
    setEditing(true);
    setTables(null);
    try {
      const current = parseSearch(source);
      const { loadSqlJs } = await import("../runtime/host");
      const SQL = await loadSqlJs();
      const db = new SQL.Database();
      try {
        db.run(schema);
        const available = searchableTables(db);
        setIndexes(current);
        setTableName(available.find(({ table }) => [...current.values()].some((index) => index.table === table))?.table ?? available[0]?.table ?? "");
        setTables(available);
      } finally { db.close(); }
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    }
  };

  const selectColumn = (column: string, checked: boolean) => {
    if (!table) return;
    const columns = existing?.[1].columns ?? [];
    const selected = checked ? [...columns, column] : columns.filter((name) => name !== column);
    const next = new Map(indexes);
    const id = existing?.[0] ?? table.index;
    if (!existing && next.has(id)) {
      setError(`The index name ${id} is already in use. Rename it in search.json before adding this table.`);
      return;
    }
    setError("");
    if (selected.length) next.set(id, { table: table.table, key: table.key, columns: selected });
    else next.delete(id);
    setIndexes(next);
  };

  const save = () => {
    const next = JSON.stringify({ version: 1, indexes: Object.fromEntries(indexes) }, null, 2) + "\n";
    try {
      parseSearch(next);
      onSave(next);
      setEditing(false);
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    }
  };

  if (!editing) return <Button onClick={() => void open()}>Choose searchable columns</Button>;
  return <section className="module-current" aria-label="Searchable columns">
    {error && <p role="alert">{error}</p>}
    {!tables && !error && <LoadingBlock label="Reading app tables" rows={2} />}
    {tables?.length === 0 && <p>Add a table with an INTEGER PRIMARY KEY in schema.sql to create a search index.</p>}
    {tables && tables.length > 0 && <>
      <Field label="Table">
        <Select value={tableName} onChange={(event) => setTableName(event.target.value)}>
          {tables.map(({ table }) => <option key={table} value={table}>{table}</option>)}
        </Select>
      </Field>
      {table && <fieldset className="module-option-list"><legend>Searchable columns</legend>
        {table.columns.map((column) => <label key={column} className="module-option-choice">
          <input type="checkbox" checked={existing?.[1].columns.includes(column) ?? false} onChange={(event) => selectColumn(column, event.target.checked)} />
          {column}
        </label>)}
      </fieldset>}
      <p>Saving updates search.json. Publish the app to apply the new selection.</p>
    </>}
    <div className="module-settings-actions">
      <Button onClick={() => setEditing(false)}>Cancel</Button>
      <Button onClick={save} disabled={!tables?.length}>Save search indexes</Button>
    </div>
  </section>;
}
