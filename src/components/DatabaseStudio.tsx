import { ChevronDown, ChevronRight, Clock3, Code2, Database, Download, FileCode2, History, KeyRound, Pencil, Play, Plus, Search, Table2, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { byteSizeLabel } from "../lib/size";
import type { DatabaseBackup, DatabaseRunResult, DatabaseTable, DatabaseAdminHost } from "../runtime/host";
import { quoteIdentifier } from "../runtime/preview-sqlite";
import { gridQuery, type BrowseOptions } from "../runtime/database-grid";
import { Badge, Button, Card, Dialog, EmptyState, IconButton, Input, LoadingBlock, Segmented, TabBar, Outcome } from "./ui";
import { DatabaseRows, ExportRows, cellKind, cellText } from "./DatabaseRows";
import { SqlEditor } from "./SqlEditor";
import { classifySql } from "./sql-statements";
import { message as errorText } from "./access-requests";
import "./database-studio.css";

type StudioTab = "data" | "sql" | "schema" | "backups";
type Props = {
  host: DatabaseAdminHost;
  onEditSchema?: () => void;
  onExportDatabase: () => void;
  target?: "local" | "deployed";
  deployedLabel?: string;
  maintenance?: boolean;
  onTargetChange?: (target: "local" | "deployed") => void;
};

const defaultOptions: BrowseOptions = {};

type Query = { id: string; initial: string };
type HistoryItem = { sql: string; elapsedMs: number; ok: boolean };

export function DatabaseStudio({ host, onEditSchema, onExportDatabase, target = "local", deployedLabel, maintenance, onTargetChange }: Props) {
  const [tab, setTab] = useState<StudioTab>("data");
  const [tables, setTables] = useState<DatabaseTable[]>([]);
  const [ready, setReady] = useState(false);
  const [selected, setSelected] = useState("");
  const [grid, setGrid] = useState<{table: string; options: BrowseOptions}>();
  const studio = useRef<HTMLElement>(null);
  const [compact, setCompact] = useState(false);
  const [picking, setPicking] = useState(false);
  const [collapsed, setCollapsed] = useState(false);
  const [search, setSearch] = useState("");
  const [version, setVersion] = useState(0);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [dirty, setDirty] = useState(false);
  const [leave, setLeave] = useState<() => void>();
  const [queries, setQueries] = useState<Query[]>([]);
  const [active, setActive] = useState("");
  const [history, setHistory] = useState<HistoryItem[]>([]);
  const nextId = useRef(1);
  const live = target === "deployed";
  const refresh = () => setVersion(n => n + 1);

  useEffect(() => {
    let current = true;
    host.inspectDatabase().then(next => {
      if (!current) return;
      setTables(next);
      setSelected(name => next.some(t => t.name === name) ? name : next[0]?.name ?? "");
      setError("");
      setReady(true);
    }, cause => {
      if (!current) return;
      setError(errorText(cause));
      setReady(true);
    });
    return () => { current = false; };
  }, [host, version]);

  useEffect(() => {
    const observer = new ResizeObserver(([entry]) => {
      const {width, height} = entry.contentRect;
      if (width) setCompact(width <= 740 || (width <= 960 && height < 400));
    });
    observer.observe(studio.current!);
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    const viewport = window.visualViewport;
    const panel = studio.current;
    if (!compact || !viewport || !panel) return;
    const fitDialog = () => {
      panel.style.setProperty("--db-visible-top", viewport.offsetTop + "px");
      panel.style.setProperty("--db-visible-height", viewport.height + "px");
    };
    fitDialog();
    viewport.addEventListener("resize", fitDialog);
    viewport.addEventListener("scroll", fitDialog);
    return () => {
      viewport.removeEventListener("resize", fitDialog);
      viewport.removeEventListener("scroll", fitDialog);
    };
  }, [compact]);

  useEffect(() => {
    if (tab !== "sql") return;
    const tabs = studio.current?.querySelector(".db-console [role=tablist]");
    const current = tabs?.querySelector<HTMLElement>('[aria-selected="true"]');
    if (tabs && current) {
      const area = tabs.getBoundingClientRect();
      const item = current.getBoundingClientRect();
      if (item.right > area.right) tabs.scrollLeft += Math.ceil(item.right - area.right) + 2;
      if (item.left < area.left) tabs.scrollLeft -= Math.ceil(area.left - item.left) + 2;
    }
  }, [active, tab, compact]);

  const options = grid?.table === selected ? grid.options : defaultOptions;

  const navigate = (action: () => void) => {
    if (busy) return;
    if (dirty) setLeave(() => action);
    else action();
  };
  const openQuery = (initial: string) => {
    if (busy) return;
    const id = String(nextId.current++);
    setQueries(current => [...current, {id, initial}]);
    setActive(id);
    setTab("sql");
  };
  const changeTab = (next: StudioTab) => {
    if (tab === next) return;
    navigate(() => {
      if (next === "sql" && !queries.length) openQuery(selected ? gridQuery(selected, options).sql : "SELECT sqlite_version() AS version;");
      else setTab(next);
    });
  };
  const selectTable = (name: string) => {
    if (tab === "sql") { openQuery(gridQuery(name, {}).sql); return; }
    if (selected === name) setCollapsed(value => !value);
    else navigate(() => { setSelected(name); setGrid(undefined); setCollapsed(false); });
  };
  const closeQuery = () => {
    const rest = queries.filter(q => q.id !== active);
    setQueries(rest);
    setActive(rest.at(-1)?.id ?? "");
    if (!rest.length) setTab("data");
  };
  const visible = tables.filter(t => t.name.toLowerCase().includes(search.toLowerCase()));

  const tableList = <>
      <label><Search size={14} /><Input type="search" aria-label="Find table" placeholder="Search tables" value={search} onChange={e => setSearch(e.target.value)} /></label>
      <div className="db-list">
        {visible.map(t => {
          const current = tab !== "sql" && selected === t.name;
          const expanded = current && !collapsed && !picking;
          return <div key={t.name}>
            <button aria-current={current} aria-expanded={current && !picking ? expanded : undefined}
              title={tab === "sql" ? `Query ${t.name}` : t.name} onClick={() => {
                if (picking) {
                  setPicking(false);
                  setSearch("");
                  if (current) return;
                }
                selectTable(t.name);
              }}>
              <Table2 size={15} /><span>{t.name}</span><small>{t.totalRows}</small>
              {current && !picking && <ChevronRight className="db-disclosure" size={13} />}
            </button>
            {expanded && <ul aria-label={`Columns in ${t.name}`}>{t.columns.map(column =>
              <li key={column} title={column}>{column}</li>)}</ul>}
          </div>;
        })}
        {!!tables.length && !visible.length && <p>No matching tables</p>}
      </div>
  </>;
  const pickerLabel = tab === "sql" ? "Query a table" : "Select table";
  const tablePicker = compact && tables.length > 0 ? (
    <Button className="db-table-trigger" aria-haspopup="dialog" aria-label={pickerLabel}
      disabled={busy} onClick={() => { setSearch(""); setPicking(true); }}>
      <Table2 size={16} /><span>{tab === "sql" ? pickerLabel : selected}</span><ChevronDown size={15} />
    </Button>
  ) : null;

  return (
    <section ref={studio} className={compact ? "database-studio db-compact" : "database-studio"} aria-label="Database panel">
      <header className="database-studio-header">
        <TabBar label="Database views" className="data-views" value={tab} onChange={changeTab} items={[
          { id: "data", label: "Rows", icon: <Table2 size={14} /> },
          { id: "sql", label: "SQL", icon: <Code2 size={14} /> },
          { id: "schema", label: "Schema", icon: <FileCode2 size={14} /> },
          { id: "backups", label: "Backups", icon: <History size={14} /> },
        ]} />
        {!onTargetChange && <span className="db-note" title="The preview uses test rows stored in this browser."><Database size={13} />Test rows in this browser</span>}
        {onTargetChange && <Segmented label="Which rows" value={target} disabled={busy}
          onChange={next => { if (next !== target) navigate(() => onTargetChange(next)); }}
          options={[{ value: "deployed", label: "Live app" }, { value: "local", label: "Test rows in this browser" }]} />}
      </header>
      {live && <div className="live-database-banner"><Badge tone="warning">Live</Badge>
        <span>{maintenance ? <>The app is in maintenance, so its rows cannot change. Take it out in Settings &gt; General.</> : <>Changes reach <strong>{deployedLabel || "the published app"}</strong> immediately.</>}</span></div>}
      {error && <div role="alert" className="db-error">{error} <button onClick={refresh}>Retry</button></div>}
      <div className="db-workspace" hidden={tab === "backups"}>
        {!compact && !picking && <aside className="db-sidebar" aria-label="Database tables">
          <div className="db-table-count">Tables <span>{tables.length}</span></div>
          {tableList}
        </aside>}
        <div className="db-main">
          {tab === "data" && (selected ?
            <DatabaseRows tablePicker={tablePicker} key={selected} host={host} name={selected} version={version} refresh={refresh} options={options} setOptions={options => setGrid({table: selected, options})}
              onExport={onExportDatabase} onQuery={openQuery} onDirty={setDirty} onBusy={setBusy} live={live} />
            : !ready ? <LoadingBlock label="Reading tables" /> : !error && <StudioEmpty title="No tables yet" detail="Open Schema to add your first table in schema.sql." />)}
          <div className="db-console" hidden={tab !== "sql"}>
            <TabBar label="SQL queries" value={active} onChange={setActive} items={queries.map(q => ({id:q.id, label:"Query " + q.id}))}
              end={<><IconButton label="New query" onClick={() => openQuery("")}><Plus size={15} /></IconButton>
                <IconButton label="Close query" disabled={busy} onClick={closeQuery}><X size={15} /></IconButton></>} />
            {queries.map(q => <SqlConsole tablePicker={active === q.id && tab === "sql" ? tablePicker : null} key={q.id} host={host} tables={tables} initial={q.initial} visible={active === q.id && tab === "sql"}
              live={live} history={history} onHistory={item => setHistory(items => [item, ...items].slice(0, 30))}
              onMutated={refresh} busy={busy} onBusy={setBusy} />)}
          </div>
          {tab === "schema" && <SchemaView tablePicker={tablePicker} key={selected} name={selected} host={host} onEdit={onEditSchema} />}
        </div>
      </div>
      {tab === "backups" && <BackupsView host={host} tables={tables} deployed={live} onExport={onExportDatabase} onRestored={() => {
        setGrid(undefined);
        setQueries([]);
        setHistory([]);
        refresh();
      }} />}
      {picking && <Dialog title={pickerLabel} className="db-picker" onClose={() => { setPicking(false); setSearch(""); }}>
        {tableList}
      </Dialog>}
      {leave && <Dialog title="Discard unsaved edits?" description={`Leaving ${selected} will discard your cell edits.`} onClose={() => setLeave(undefined)}
        footer={<><Button onClick={() => setLeave(undefined)}>Keep editing</Button>
          <Button variant="danger" onClick={() => { setDirty(false); setLeave(undefined); leave(); }}>Discard edits</Button></>}>
        <span />
      </Dialog>}
    </section>
  );
}

function SchemaView({name, host, onEdit, tablePicker}: {tablePicker: ReactNode; name: string; host: DatabaseAdminHost; onEdit?: () => void}) {
  const [info, setInfo] = useState<DatabaseRunResult[]>();
  const [error, setError] = useState("");
  useEffect(() => {
    if (!name) return;
    let current = true;
    Promise.all(["table_info", "index_list", "foreign_key_list"].map(op => host.runSql(`PRAGMA ${op}(${quoteIdentifier(name)})`)))
      .then(result => { if (current) setInfo(result); }, cause => { if (current) setError(errorText(cause)); });
    return () => { current = false; };
  }, [host, name]);
  return <section className="db-schema">
    <div className="db-tools">{tablePicker ?? <strong>{name || "No tables yet"}</strong>}
      {onEdit && <Button size="sm" onClick={onEdit}><Pencil size={13} />Edit schema.sql</Button>}
    </div>
    <p>Define tables and indexes in schema.sql. Review the changes when you publish.</p>
    {error && <p className="db-error" role="alert">{error}</p>}
    {name && !info && !error && <LoadingBlock label="Reading schema" />}
    {info && <>
      <h3>Columns</h3>
      <div className="db-schema-columns"><table className="data-table"><thead><tr><th>Name</th><th>Type</th><th>Required</th><th>Default</th></tr></thead>
        <tbody>{info[0].rows.map(c => <tr key={String(c.name)}><td>{!!c.pk && <KeyRound size={12} aria-label="Primary key" />} {String(c.name)}</td>
          <td>{String(c.type || "ANY")}</td><td>{c.notnull ? "Yes" : "No"}</td><td>{String(c.dflt_value ?? "None")}</td></tr>)}</tbody>
      </table></div>
      <h3>Indexes · {info[1].rows.length}</h3>
      {info[1].rows.map(i => <code key={String(i.name)}>{String(i.name)}{i.unique ? " · unique" : ""}</code>)}
      <h3>Foreign keys · {info[2].rows.length}</h3>
      {info[2].rows.map((fk,i) => <code key={i}>{String(fk.from)} → {String(fk.table)}.{String(fk.to ?? "primary key")}</code>)}
    </>}
  </section>;
}

function StudioEmpty({title, detail}: {title: string; detail: string}) {
  return <EmptyState className="studio-empty" icon={<Table2 size={22} />} title={title} description={detail} />;
}
function BackupsView({ host, tables, deployed, onExport, onRestored }: {
  host: DatabaseAdminHost;
  tables: DatabaseTable[];
  deployed: boolean;
  onExport: () => void;
  onRestored: () => void;
}) {
  const rowCount = tables.reduce((total, table) => total + table.totalRows, 0);
  const supportsRestore = Boolean(host.listDatabaseBackups && host.createDatabaseBackup && host.restoreDatabaseBackup);
  const [backups, setBackups] = useState<DatabaseBackup[]>([]);
  const [restoreId, setRestoreId] = useState("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");

  const loadBackups = async () => {
    if (!host.listDatabaseBackups) return;
    setBackups(await host.listDatabaseBackups());
  };

  useEffect(() => { void loadBackups().catch((cause) => setError(errorText(cause))); }, [host]);

  const saveBackup = async (change: () => Promise<unknown>, success: string, afterReadBack?: () => void) => {
    setBusy(true);
    setError("");
    setMessage("");
    try {
      await change();
      await loadBackups();
      afterReadBack?.();
      setMessage(success);
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setBusy(false);
    }
  };

  const createBackup = () => {
    const create = host.createDatabaseBackup;
    if (!create) return;
    return saveBackup(() => create.call(host, "Manual backup"), "Backup created");
  };

  const restoreBackup = () => {
    const restore = host.restoreDatabaseBackup;
    if (!restore || !restoreId) return;
    return saveBackup(async () => {
      await restore.call(host, restoreId);
      setRestoreId("");
    }, "Backup restored", onRestored);
  };

  return (
    <div className="studio-document-view backups-view">
      <header>
        <div><h3>{deployed ? "Rows of the published app" : "Test rows in this browser"}</h3><span>Export, under More, takes the accounts, the rows and the rules.</span></div>
        {supportsRestore
          ? <Button variant="primary" onClick={() => void createBackup()} disabled={busy}><History size={14} /> Create backup</Button>
          : <Button onClick={onExport}><Download size={14} /> Download rows</Button>}
      </header>
      <Card className="backup-card">
        <span className="backup-icon"><Clock3 size={24} /></span>
        <div><small>{tables.length} table{tables.length === 1 ? "" : "s"} · {rowCount} row{rowCount === 1 ? "" : "s"}</small></div>
        {rowCount > 0 && <Button onClick={onExport}><Download size={14} /> Download rows</Button>}
      </Card>
      <Outcome className="backup-message" text={message} />
      {error && <div className="backup-error" role="alert">{error}</div>}
      {supportsRestore ? (
        backups.length > 0 ? (
          <ul className="backup-list" aria-label="Database backups">
            {backups.map((backup) => (
              <li key={backup.id}>
                <div><strong>{backup.label}</strong><small>{new Date(backup.createdAt).toLocaleString()} · {byteSizeLabel(backup.sizeBytes)}{backup.holds?.length ? ` · ${backupHolds(backup.holds)}` : ""}</small></div>
                {restoreId === backup.id ? (
                  <div className="backup-confirm"><span>{backup.holds?.length ? `Replace the app's ${backupHolds(backup.holds)}?` : "Replace the app's rows? Accounts and uploads stay."}</span><Button variant="danger" onClick={() => void restoreBackup()} disabled={busy}>Confirm restore</Button><Button onClick={() => setRestoreId("")} disabled={busy}>Cancel</Button></div>
                ) : <Button onClick={() => setRestoreId(backup.id)} disabled={busy}>Restore</Button>}
              </li>
            ))}
          </ul>
        ) : <div className="future-backups"><History size={20} /><div><strong>No restore points yet</strong><p>{deployed ? "Create a backup before changing the tables. The published app keeps each one in its folder on the machine that serves it." : "Create a backup before changing the tables. This preview keeps five. A published copy keeps its backups on the machine that hosts it."}</p></div></div>
      ) : <div className="future-backups"><History size={20} /><div><strong>Managed restore is not available for this target yet</strong><p>Download a consistent SQLite snapshot before changing the deployed database.</p></div></div>}
    </div>
  );
}

function backupHolds(holds: string[]) {
  const data = holds.includes("data"), sources = holds.includes("sources");
  return data && sources ? "data and saved sources" : data ? "data, accounts and files" : "saved sources";
}

function SqlConsole({ tablePicker, host, tables, initial, visible, live, history, onHistory, onMutated, busy, onBusy }: {
  host: DatabaseAdminHost;
  tables: DatabaseTable[];
  tablePicker: ReactNode;
  initial: string;
  visible: boolean;
  live: boolean;
  history: HistoryItem[];
  onHistory: (item: HistoryItem) => void;
  onMutated: () => void;
  busy: boolean;
  onBusy: (busy: boolean) => void;
}) {
  const [query, setQuery] = useState(initial);
  const [selection, setSelection] = useState("");
  const [result, setResult] = useState<DatabaseRunResult | null>(null);
  const [error, setError] = useState("");
  const [running, setRunning] = useState(false);
  const [showHistory, setShowHistory] = useState(false);
  const [lastRead, setLastRead] = useState(true);
  const [confirming, setConfirming] = useState<{ sql: string; description: string } | null>(null);
  const editorSchema = useMemo(() => Object.fromEntries(tables.map((table) => [table.name, table.columns])), [tables]);

  const run = async (sql = selection.trim() ? selection : query, confirmed = false) => {
    if (!sql.trim() || busy || !visible) return;
    const kind = classifySql(sql);
    if (!confirmed && (kind.danger || (live && !kind.read))) {
      setConfirming({sql, description: [kind.danger, live && "This changes the live app."].filter(Boolean).join(" ")});
      return;
    }
    onBusy(true);
    setShowHistory(false);
    setConfirming(null);
    setRunning(true);
    setError("");
    const started = performance.now();
    try {
      const next = await host.runSql(sql);
      setResult(next);
      setLastRead(kind.read);
      onHistory({sql, elapsedMs: next.elapsedMs, ok: true});
      if (!kind.read) onMutated();
    } catch (cause) {
      setResult(null);
      setError(errorText(cause));
      onHistory({sql, elapsedMs: performance.now() - started, ok: false});
      if (!kind.read) onMutated();
    } finally {
      setRunning(false);
      onBusy(false);
    }
  };

  return (
    <div className="standalone-sql" hidden={!visible}>
      <div className="sql-surface">
        <div className="sql-query-title">
          {tablePicker ?? <span>SQLite · Ctrl / ⌘ + Enter</span>}
          <button disabled={busy || !query.trim()} onClick={() => void run()} aria-busy={running || undefined}>
            <Play size={12} fill="currentColor" /> {running ? "Running…" : selection.trim() ? "Run selection" : "Run query"}
          </button>
        </div>
        <div className="standalone-editor"><SqlEditor value={query} schema={editorSchema} onChange={setQuery} onSelection={setSelection} onExecute={() => void run()} /></div>
        <div className="sql-result-tabs" role="tablist" aria-label="Query output">
          <button type="button" role="tab" aria-selected={!showHistory} className={!showHistory ? "active" : ""} onClick={() => setShowHistory(false)}>Results</button>
          <button type="button" role="tab" aria-selected={showHistory} className={showHistory ? "active" : ""} onClick={() => setShowHistory(true)}>History <span>{history.length}</span></button>
          {result && !showHistory && <small>{lastRead || result.columns.length > 0 ? `${result.rows.length} row${result.rows.length === 1 ? "" : "s"}` : `${result.changes} row${result.changes === 1 ? "" : "s"} affected`} · {result.elapsedMs.toFixed(1)} ms</small>}
          {result && !showHistory && !!result.columns.length && <ExportRows name="query" columns={result.columns} rows={result.rows} />}
        </div>
        <div className="standalone-results">{showHistory ? <QueryHistory history={history} onSelect={(sql) => { setQuery(sql); setShowHistory(false); }} /> : <QueryResult result={result} error={error} read={lastRead} />}</div>
      </div>
      <Dialog
        open={confirming !== null}
        title="Run this statement?"
        description={confirming?.description}
        onClose={() => setConfirming(null)}
        footer={<>
          <Button onClick={() => setConfirming(null)}>Cancel</Button>
          <Button variant="danger" onClick={() => confirming && void run(confirming.sql, true)}>Run statement</Button>
        </>}
      >
        <pre className="sql-confirm-preview"><code>{confirming?.sql}</code></pre>
      </Dialog>
    </div>
  );
}

function QueryResult({ result, error, read }: { result: DatabaseRunResult | null; error: string; read: boolean }) {
  if (error) return <div className="sql-error" role="alert"><strong>SQLite error</strong><code>{error}</code></div>;
  if (!result) return <StudioEmpty title="Nothing yet" detail="Run the query above. The rows show up here." />;
  if (result.columns.length === 0 && read) return <table className="data-table"><thead><tr><th className="row-index">#</th><th>Result</th></tr></thead><tbody><tr><td className="row-index" /><td className="data-table-empty">0 rows</td></tr></tbody></table>;
  if (result.columns.length === 0) return <div className="sql-success"><strong>Query executed</strong><span>{result.changes} row{result.changes === 1 ? "" : "s"} affected</span></div>;
  return <table className="data-table"><thead><tr><th className="row-index">#</th>{result.columns.map((column, i) => <th key={i}>{column}</th>)}</tr></thead><tbody>{result.rows.map((row, index) => <tr key={index}><td className="row-index">{index + 1}</td>{result.columns.map((column, i) => <td key={i} data-kind={cellKind(row[column])} title={cellText(row[column])}>{cellText(row[column])}</td>)}</tr>)}</tbody></table>;
}

function QueryHistory({ history, onSelect }: { history: HistoryItem[]; onSelect: (sql: string) => void }) {
  if (history.length === 0) return <StudioEmpty title="No query history" detail="Queries executed in this session will appear here." />;
  return <div className="query-history">{history.map((item, index) => <button key={`${item.sql}-${index}`} onClick={() => onSelect(item.sql)}><i className={item.ok ? "ok" : "error"} /><code>{item.sql}</code><span>{item.elapsedMs.toFixed(1)} ms</span></button>)}</div>;
}
