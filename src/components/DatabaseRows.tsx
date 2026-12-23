import { ArrowDown, ArrowUp, Binary, Check, ChevronLeft, ChevronRight, ChevronsUpDown, Code2, Download, Hash, KeyRound, ListFilter, Pencil, Plus, RefreshCw, Table2, Trash2, Type, X } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import type { SqlValue } from "sql.js";
import { csvRows, gridQuery, insertProblem, numberProblem, type BrowseOptions, type CellEdit, type RowFilter } from "../runtime/database-grid";
import type { DatabaseAdminHost, DatabaseColumn, DatabasePage } from "../runtime/host";
import { message } from "./access-requests";
import { Button, Dialog, IconButton, Input, LoadingBlock, Menu, Select } from "./ui";

export function cellKind(value: SqlValue) {
  return value === null ? "null" : typeof value === "number" ? "number" : "text";
}

export function cellText(value: SqlValue) {
  if (value === null) return "NULL";
  if (value === "") return '""';
  if (value instanceof Uint8Array) return `[blob · ${value.byteLength} bytes]`;
  return String(value);
}

function ColumnIcon({column}: {column: DatabaseColumn}) {
  if (column.primaryKey) return <KeyRound size={14} className="db-key" aria-label="Primary key" />;
  if (/INT|REAL|DOUB|FLOA|NUM|DEC/i.test(column.type)) return <Hash size={14} />;
  if (/BLOB/i.test(column.type)) return <Binary size={14} />;
  return <Type size={14} />;
}

function download(name: string, parts: BlobPart[], type: string) {
  const link = document.createElement("a");
  link.href = URL.createObjectURL(new Blob(parts, { type }));
  link.download = name;
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 1000);
}

const csvType = "text/csv;charset=utf-8";

export function ExportRows({ name, columns, rows, database, table, disabled }: {
  name: string;
  columns: string[];
  rows: Record<string, SqlValue>[];
  database?: () => void;
  table?: { filtered: boolean; multiplePages: boolean; exportAll: () => void };
  disabled?: boolean;
}) {
  const unavailable = disabled || !columns.length;
  return <Menu label="Export rows" trigger={<><Download size={14} /> CSV</>} items={[
    ...(table ? [{ label: table.filtered ? "Filtered rows as CSV" : "Table as CSV", onSelect: table.exportAll, disabled: unavailable }] : []),
    ...(!table || table.multiplePages ? [{
      label: table ? "Page as CSV" : "Results as CSV", disabled: unavailable,
      onSelect: () => download(name + ".csv", [csvRows(columns, rows)], csvType),
    }] : []),
    { label: database ? "Page as JSON" : "Results as JSON", disabled: unavailable,
      onSelect: () => download(name + ".json", [JSON.stringify(rows, null, 2)], "application/json") },
    ...(database ? [{ label: "Download SQLite database", onSelect: database, separated: true, disabled }] : []),
  ]} />;
}

function FilterForm({ columns, filter, onApply, disabled }: {
  columns: DatabaseColumn[];
  filter?: RowFilter;
  onApply: (filter?: RowFilter) => void;
  disabled: boolean;
}) {
  const [draft, setDraft] = useState<RowFilter>(filter ?? {
    column: (columns.find(c => /text/i.test(c.type)) ?? columns[0]).name, operator: "contains", value: "",
  });
  return <form className="db-filter" onSubmit={event => { event.preventDefault(); onApply(draft); }}>
    <Select disabled={disabled} aria-label="Filter column" value={draft.column} onChange={e => setDraft({...draft, column: e.target.value})}>
      {columns.map(column => <option key={column.name}>{column.name}</option>)}
    </Select>
    <Select disabled={disabled} aria-label="Filter operator" value={draft.operator} onChange={e => setDraft({...draft, operator: e.target.value as RowFilter["operator"]})}>
      {["contains", "=", "!=", "<", ">", "<=", ">="].map(op => <option key={op}>{op}</option>)}
      <option value="isNull">is NULL</option><option value="notNull">is not NULL</option>
    </Select>
    {draft.operator !== "isNull" && draft.operator !== "notNull" && <Input disabled={disabled} autoFocus aria-label="Filter value" placeholder="Value" value={draft.value} onChange={e => setDraft({...draft, value: e.target.value})} />}
    <Button size="sm" disabled={disabled} type="submit">Apply</Button>
    <IconButton label="Clear filter" disabled={disabled} onClick={() => onApply()}><X size={14} /></IconButton>
  </form>;
}

type TableRow = DatabasePage["rows"][number];

function canEdit(row: TableRow, col: DatabaseColumn, shadowedId: boolean) {
  return !shadowedId && Number.isSafeInteger(row.rowId) && !col.primaryKey &&
    !(row.values[col.name] instanceof Uint8Array) && !/BLOB/i.test(col.type);
}

function hasChange(edit: CellEdit) {
  return edit.value !== edit.expected && !(typeof edit.expected === "number" && String(edit.expected) === edit.value);
}

function RowEditor({ row, position, column, columns, edits, onApply, onClose }: {
  row: TableRow;
  position: number;
  column?: string;
  columns: DatabaseColumn[];
  edits: CellEdit[];
  onApply: (next: CellEdit[]) => void;
  onClose: () => void;
}) {
  const focus = useRef<HTMLTextAreaElement>(null);
  const [draft, setDraft] = useState(() => edits.filter(edit => edit.rowId === row.rowId));
  const otherRows = edits.filter(edit => edit.rowId !== row.rowId);
  const next = [...otherRows, ...draft.filter(hasChange)];
  const setValue = (columnName: string, value: string | null) => {
    setDraft(current => [...current.filter(edit => edit.columnName !== columnName),
      { rowId: Number(row.rowId), columnName, expected: row.values[columnName], value }]);
  };
  return <Dialog title={`Edit row ${position}`} initialFocus={focus} onClose={onClose}
    description="Apply edits to the grid, then save them together."
    footer={<><Button onClick={onClose}>Cancel</Button>
      <Button variant="primary" disabled={next.length > 500} onClick={() => onApply(next)}>Apply edits</Button></>}>
    <div className="db-fields">
      {columns.map(col => {
        const edit = draft.find(item => item.columnName === col.name);
        const value = edit ? edit.value : row.values[col.name];
        const label = <>{col.name} <small>{col.type}{col.primaryKey ? " · PK" : ""}</small></>;
        if (!canEdit(row, col, false)) return <div key={col.name} className="db-readonly">
          <span>{label}</span><code>{cellText(value)}</code>
        </div>;
        return <div key={col.name}>
          <label>{label}
            <textarea ref={column === col.name ? focus : undefined} rows={/TEXT|CHAR|CLOB/i.test(col.type) ? 2 : 1} className="ui-textarea"
              value={value === null ? "" : String(value)} placeholder={value === null ? "NULL" : "Empty string"}
              onChange={event => setValue(col.name, event.target.value)} />
          </label>
          {!col.notNull && <Select aria-label={`Value mode for ${col.name}`} value={value === null ? "null" : "value"}
            onChange={event => setValue(col.name, event.target.value === "null" ? null : "")}>
            <option value="value">Value</option><option value="null">NULL</option>
          </Select>}
        </div>;
      })}
      {next.length > 500 && <p role="alert" className="db-error">Save the first 500 cells before editing more.</p>}
    </div>
  </Dialog>;
}

type Props = {
  tablePicker: ReactNode;
  host: DatabaseAdminHost;
  name: string;
  version: number;
  options: BrowseOptions;
  setOptions: (options: BrowseOptions) => void;
  refresh: () => void;
  onQuery: (query: string) => void;
  onExport: () => void;
  onDirty: (dirty: boolean) => void;
  onBusy: (busy: boolean) => void;
  live: boolean;
};

export function DatabaseRows({tablePicker, host, name, version, options, setOptions, refresh, onQuery, onExport, onDirty, onBusy, live}: Props) {
  const [data, setData] = useState<DatabasePage>();
  const [filtering, setFiltering] = useState(!!options.filter);
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [rowEditor, setRowEditor] = useState<{row: TableRow; position: number; column?: string}>();
  const [editing, setEditing] = useState<CellEdit>();
  const [edits, setEdits] = useState<CellEdit[]>([]);
  const [deleting, setDeleting] = useState<number>();
  const [insert, setInsert] = useState<Record<string, string | null>>();
  const dirty = edits.length > 0 || !!editing;
  const [exported, setExported] = useState<number>();
  const exporting = useRef<AbortController | null>(null);
  const locked = dirty || saving || loading || exported !== undefined;
  const { page = 0, pageSize = 50, sortColumn, sortDirection, filter } = options;
  const pages = Math.max(1, Math.ceil((data?.totalRows ?? 0) / pageSize));
  const columns = data?.columns ?? [];
  const shadowedId = columns.some(c => ["rowid","__konae_rowid"].includes(c.name.toLowerCase()));

  useEffect(() => { onDirty(dirty); }, [dirty, onDirty]);
  useEffect(() => {
    let current = true;
    setLoading(true);
    setError("");
    host.browseTable(name, options).then(next => {
      if (!current) return;
      const last = Math.max(0, Math.ceil(next.totalRows / pageSize) - 1);
      if (page > last) { setOptions({...options, page: last}); return; }
      setData(next);
      setLoading(false);
    }, cause => {
      if (!current) return;
      setData(undefined);
      setError(message(cause));
      setLoading(false);
    });
    return () => { current = false; };
  }, [host, name, options, version]);

  useEffect(() => () => exporting.current?.abort(), []);
  const exportAll = async () => {
    if (!data || locked || exporting.current) return;
    const controller = new AbortController();
    exporting.current = controller;
    setExported(0);
    onBusy(true);
    setError("");
    try {
      const keys = columns.map(c => c.name);
      const parts: Blob[] = [];
      for (let index = 0; index < pages; index++) {
        const batch = pages === 1 ? data : await host.browseTable(name, {...options, page: index});
        if (controller.signal.aborted) return;
        const expected = Math.min(pageSize, data.totalRows - index * pageSize);
        if (batch.totalRows !== data.totalRows || batch.rows.length !== expected ||
            batch.columns.length !== keys.length || batch.columns.some((column, i) => column.name !== keys[i])) {
          throw new Error("The table changed during export. Refresh and try again.");
        }
        parts.push(new Blob([csvRows(keys, batch.rows.map(row => row.values), index === 0)]));
        setExported(index * pageSize + expected);
      }
      download(name + (filter ? "-filtered.csv" : ".csv"), parts, csvType);
    } catch (cause) {
      if (!controller.signal.aborted) setError(message(cause));
    } finally {
      exporting.current = null;
      setExported(undefined);
      onBusy(false);
    }
  };

  const sort = (column: string) => {
    const direction = column !== sortColumn ? "ASC" : sortDirection === "ASC" ? "DESC" : undefined;
    setOptions({...options, page: 0, sortColumn: direction ? column : undefined, sortDirection: direction});
  };
  const discard = () => { setEditing(undefined); setEdits([]); setError(""); };
  const stage = (edit: CellEdit) => {
    if (edits.length >= 500 && !edits.some(e => e.rowId === edit.rowId && e.columnName === edit.columnName)) {
      setError("Save the first 500 cells before editing more.");
      setEditing(undefined);
      return;
    }
    const rest = edits.filter(e => e.rowId !== edit.rowId || e.columnName !== edit.columnName);
    if (hasChange(edit)) rest.push(edit);
    setEdits(rest);
    setEditing(undefined);
  };
  const save = async (write: () => Promise<unknown>) => {
    if (saving) return;
    setSaving(true);
    onBusy(true);
    setError("");
    try {
      await write();
      discard();
      setInsert(undefined);
      setDeleting(undefined);
      refresh();
    } catch (cause) {
      setError(message(cause));
    } finally {
      setSaving(false);
      onBusy(false);
    }
  };
  const cell = (row: TableRow, col: DatabaseColumn, position: number) => {
    const {rowId, values} = row;
    const expected = values[col.name];
    const changed = edits.find(e => e.rowId === rowId && e.columnName === col.name);
    const value = changed ? changed.value : expected;
    const active = editing && editing.rowId === rowId && editing.columnName === col.name;
    const readOnly = !canEdit(row, col, shadowedId);
    return <td key={col.name} data-changed={!!changed} className={active ? "db-editing" : undefined}>
      {active ? <div className="db-cell-input">
        <textarea autoFocus aria-label={`Edit ${col.name}`} rows={1} placeholder={editing.value === null ? "NULL" : ""} value={editing.value ?? ""}
          onChange={e => setEditing({...editing, value: e.target.value})}
          onKeyDown={e => {
            if (e.key === "Escape") setEditing(undefined);
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) { e.preventDefault(); stage(editing); }
          }} />
        {editing.value === null && <button aria-label="Set empty string" onClick={() => stage({...editing, value: ""})}>""</button>}
        {!col.notNull && <button onClick={() => stage({...editing, value: null})}>NULL</button>}
        <button aria-label="Stage cell" onClick={() => stage(editing)}><Check size={14} /></button>
        <button aria-label="Cancel cell" onClick={() => setEditing(undefined)}><X size={14} /></button>
      </div> : <button className="db-value" disabled={readOnly || saving || !!editing || exported !== undefined} title={cellText(value)}
        data-kind={cellKind(value)} onClick={() => tablePicker ? setRowEditor({row, position, column: col.name}) : setEditing({rowId: Number(rowId), columnName: col.name, expected, value: value === null ? null : String(value)})}>{cellText(value)}</button>}
    </td>;
  };

  const addRow = <Button size="sm" variant="primary" disabled={locked || !columns.length} onClick={() => setInsert({})}><Plus size={14} /> Insert row</Button>;
  return <section className="db-rows" aria-label={`${name} table editor`}>
    <div className="db-row-header">
      {tablePicker && <div className="db-table-heading">{tablePicker}{addRow}</div>}
      <div className="db-tools">
        {!tablePicker && <strong title={name}><Table2 size={17} />{name}</strong>}
        <Button size="sm" disabled={locked || !columns.length} aria-pressed={filtering} onClick={() => setFiltering(!filtering)}>
          <ListFilter size={15} />{filter ? "Filter · 1" : "Filter"}
        </Button>
        <Button size="sm" disabled={locked} onClick={() => onQuery(gridQuery(name, options).sql)}><Code2 size={14} /> Open in SQL</Button>
        <IconButton label="Refresh" disabled={locked} onClick={refresh}><RefreshCw size={14} /></IconButton>
        <ExportRows name={name} columns={columns.map(c => c.name)} rows={data?.rows.map(r => r.values) ?? []} database={onExport}
          disabled={locked} table={{ filtered: !!filter, multiplePages: pages > 1, exportAll }} />
        {!tablePicker && addRow}
      </div>
    </div>
    {filter && !columns.length && !loading && <Button onClick={() => setOptions({})}>Clear filter</Button>}
    {filtering && columns.length > 0 && <FilterForm columns={columns} filter={filter} disabled={locked}
      onApply={next => { setOptions({...options, page: 0, filter: next}); setFiltering(!!next); }} />}
    {error && !insert && deleting === undefined && <div role="alert" className="db-error">{error}</div>}
    {exported !== undefined && <div className="db-changes">
      <span role="status">Exporting CSV · {exported} / {data?.totalRows} rows</span>
      <Button size="sm" onClick={() => exporting.current?.abort()}>Cancel</Button>
    </div>}
    {dirty && <div className="db-changes">
      <span>{editing ? "Enter to keep the change · Esc to cancel" : `${edits.length} unsaved ${edits.length === 1 ? "cell" : "cells"}`}</span>
      <Button size="sm" disabled={saving} onClick={() => { discard(); refresh(); }}>Discard</Button>
      <Button size="sm" variant="primary" loading={saving} disabled={!!editing || edits.length > 500} onClick={() => {
        const problem = edits.map((edit) => numberProblem(columns.find((column) => column.name === edit.columnName)!, edit.value)).find(Boolean);
        if (problem) setError(problem);
        else void save(() => host.updateCells(name, edits));
      }}>{live ? "Save to live app" : "Save changes"}</Button>
    </div>}
    <div className="db-scroll">
      {loading ? <LoadingBlock label="Reading table" rows={6} /> : data && <table className="db-grid">
        <thead><tr><th>#</th>{columns.map(col => <th key={col.name} scope="col" aria-sort={sortColumn !== col.name ? "none" : sortDirection === "ASC" ? "ascending" : "descending"}>
          <button disabled={locked} onClick={() => sort(col.name)}>
            <ColumnIcon column={col} />
            {col.name}<small>{col.type || "ANY"}</small>
            <span className="db-sort">{sortColumn !== col.name ? <ChevronsUpDown size={13} />
              : sortDirection === "DESC" ? <ArrowDown size={13} /> : <ArrowUp size={13} />}</span>
          </button>
        </th>)}<th aria-label="Row actions" /></tr></thead>
        <tbody>{data.rows.map((row, i) => <tr key={i}>
          <td>{tablePicker && columns.some(c => canEdit(row, c, shadowedId))
            ? <IconButton label={`Edit row ${page * pageSize + i + 1}`} disabled={saving || !!editing || exported !== undefined}
                onClick={() => setRowEditor({row, position: page * pageSize + i + 1})}><Pencil size={14} /></IconButton>
            : page * pageSize + i + 1}</td>
          {columns.map(c => cell(row, c, page * pageSize + i + 1))}
          <td><IconButton label={`Delete row ${page * pageSize + i + 1}`} disabled={locked || shadowedId || !Number.isSafeInteger(row.rowId)} onClick={() => setDeleting(Number(row.rowId))}><Trash2 size={13} /></IconButton></td>
        </tr>)}</tbody>
      </table>}
      {!loading && data?.rows.length === 0 && <div className="db-empty">
        <Table2 size={24} strokeWidth={1.5} />
        <strong>{filter ? "No rows match this filter." : "No rows yet"}</strong>
        <span>{filter ? "Try a different value or clear the filter." : "Use Insert row to add the first record."}</span>
      </div>}
    </div>
    <footer className="db-pages">
      <span>{data?.totalRows ?? 0} {filter ? "matching " : ""}{data?.totalRows === 1 ? "row" : "rows"}</span>
      <Select aria-label="Rows per page" disabled={locked} value={pageSize} onChange={e => setOptions({...options, page: 0, pageSize: Number(e.target.value)})}>
        {[25,50,100].map(size => <option key={size} value={size}>{size} / page</option>)}
      </Select>
      <IconButton label="Previous page" disabled={locked || page === 0} onClick={() => setOptions({...options, page: page - 1})}><ChevronLeft size={14} /></IconButton>
      <span className="db-position">{page + 1} <span>/</span> {pages}</span>
      <IconButton label="Next page" disabled={locked || page + 1 >= pages} onClick={() => setOptions({...options, page: page + 1})}><ChevronRight size={14} /></IconButton>
    </footer>
    {rowEditor && <RowEditor {...rowEditor} columns={columns} edits={edits} onClose={() => setRowEditor(undefined)}
      onApply={next => { setEdits(next); setRowEditor(undefined); setError(""); }} />}
    {insert && <Dialog title={`Insert into ${name}`} description={live ? "This row goes straight into the live app." : "This row stays in the test database."} onClose={() => !saving && setInsert(undefined)}
      footer={<><Button disabled={saving} onClick={() => setInsert(undefined)}>Cancel</Button>
      <Button variant="primary" loading={saving} onClick={() => { const problem = insertProblem(columns, insert); if (problem) setError(problem); else void save(() => host.insertRow(name, insert)); }}>Insert row</Button></>}>
      <div className="db-fields">{columns.map(col => {
        const value = Object.hasOwn(insert, col.name) ? insert[col.name] : undefined;
        const auto = col.primaryKey && col.type.toUpperCase() === "INTEGER" && columns.filter(c => c.primaryKey).length === 1;
        return <div key={col.name}>
          <label>{col.name} <small>{col.type}{col.primaryKey ? " · PK" : ""}</small>
            <Input value={value ?? ""} placeholder={value === null ? "NULL" : value === "" ? "Empty string" : auto ? "Automatic" : col.defaultValue !== null ? String(col.defaultValue) : col.notNull ? "Required" : "NULL"}
              onChange={e => setInsert({...insert, [col.name]:e.target.value})} />
          </label>
          <Select aria-label={`Value mode for ${col.name}`} value={value === undefined ? "default" : value === null ? "null" : "value"} onChange={e => {
            const { [col.name]: previous, ...rest } = insert;
            const mode = e.target.value;
            setInsert(mode === "default" ? rest : { ...rest, [col.name]: mode === "null" ? null : previous ?? "" });
          }}>
            <option value="default">{!auto && col.notNull && col.defaultValue === null ? "Not set" : "Default"}</option><option value="value">Value</option>{!col.notNull && <option value="null">NULL</option>}
          </Select>
        </div>;
      })}{error && <p className="db-error" role="alert">{error}</p>}</div>
    </Dialog>}
    {deleting !== undefined && <Dialog title={`Delete row from ${name}?`} description={`This removes rowid ${deleting} from ${live ? "the live app" : "the test database"}.`} onClose={() => !saving && setDeleting(undefined)}
      footer={<><Button disabled={saving} onClick={() => setDeleting(undefined)}>Cancel</Button>
      <Button variant="danger" loading={saving} onClick={() => void save(() => host.deleteRow(name, deleting))}>Delete row</Button></>}>
      {error && <p className="db-error" role="alert">{error}</p>}
    </Dialog>}
  </section>;
}
