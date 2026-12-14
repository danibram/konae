import { useCallback, useLayoutEffect, useRef, useState } from "react";
import { maxSharedCharacters, sharedRows, type QueryReview, type QuerySelection, type ReviewQuery } from "../agent/query-review";
import { Button, Checkbox, Dialog } from "./ui";
import "./query-review.css";

type PendingReview = {
  id: number;
  review: QueryReview;
  finish: (selection: QuerySelection | null) => void;
};

export function useQueryReview(owner: string, project: string, thread: number) {
  const pending = useRef<PendingReview | null>(null);
  const sequence = useRef(0);
  const [dialog, setDialog] = useState<PendingReview | null>(null);

  useLayoutEffect(() => () => pending.current?.finish(null), [owner, project, thread]);

  const reviewQuery = useCallback<ReviewQuery>((review, signal) => new Promise(resolve => {
    if (signal?.aborted) return resolve(null);
    pending.current?.finish(null);
    const cancel = () => finish(null);
    const finish = (selection: QuerySelection | null) => {
      if (pending.current?.finish !== finish) return;
      signal?.removeEventListener("abort", cancel);
      pending.current = null;
      setDialog(null);
      resolve(signal?.aborted ? null : selection);
    };
    signal?.addEventListener("abort", cancel, { once: true });
    pending.current = { id: ++sequence.current, review, finish };
    setDialog(pending.current);
  }), []);

  return { reviewQuery, dialog };
}

function toggle<T>(values: T[], item: T) {
  return values.includes(item) ? values.filter(value => value !== item) : [...values, item];
}

const pageSize = 25;

export function QueryReviewDialog({ review, finish, project }: PendingReview & { project: string }) {
  const [rows, setRows] = useState<number[]>([]);
  const [columns, setColumns] = useState<string[]>([]);
  const [page, setPage] = useState(0);
  const [preview, setPreview] = useState(false);
  const selection = { rows, columns };
  const selectedColumns = new Set(columns);
  const shared = sharedRows(review, selection);
  const json = JSON.stringify(shared, null, 2);
  const tooLarge = json.length > maxSharedCharacters;
  const total = review.rows.length;
  const offset = page * pageSize;
  const close = () => finish(null);

  return <Dialog className="query-review" title={preview ? "Review selection" : "Private query results"}
    description={`${project} · ${review.source}`} onClose={close}
    footer={<>
      <Button onClick={close}>Keep private</Button>
      {preview && <Button onClick={() => setPreview(false)}>Back</Button>}
      {preview && <Button variant="primary" onClick={event => {
        if (event.detail <= 1) finish(selection);
      }}>Share with model</Button>}
      {!preview && !!total && <Button variant="primary" disabled={!shared || tooLarge}
        onClick={() => setPreview(true)}>Review selection</Button>}
    </>}>
    {preview ? <>
      <p>These fields will go to the model provider and may stay in your conversation history.</p>
      <pre className="query-review-output">{json}</pre>
    </> : <>
      <pre className="query-review-sql">{review.statement}</pre>
      {review.error ? <p role="alert">{review.error}</p> : !total ? <p>No rows returned.</p> : <>
        <p>Choose rows and columns. Only highlighted cells and their column names can be shared.</p>
        <div className="query-review-options">
          <Checkbox label={`All rows (${total})`} checked={rows.length === total}
            onChange={event => setRows(event.target.checked ? review.rows.map((_, i) => i) : [])} />
          <Checkbox label="All columns" checked={columns.length === review.columns.length}
            onChange={event => setColumns(event.target.checked ? review.columns : [])} />
          <span role="status">{rows.length} {rows.length === 1 ? "row" : "rows"} × {columns.length} {columns.length === 1 ? "column" : "columns"}</span>
        </div>
        <div className="query-review-grid">
          <table>
            <thead><tr><th scope="col">Row</th>{review.columns.map(column =>
              <th scope="col" key={column}><Checkbox label={column || '""'} checked={selectedColumns.has(column)}
                aria-label={`Column ${column}`} onChange={() => setColumns(toggle(columns, column))} /></th>)}</tr></thead>
            <tbody>{review.rows.slice(offset, offset + pageSize).map((row, i) => {
              const index = offset + i;
              const selected = rows.includes(index);
              return <tr key={index}>
                <th scope="row"><Checkbox label={index + 1} aria-label={`Row ${index + 1}`} checked={selected}
                  onChange={() => setRows(toggle(rows, index))} /></th>
                {review.columns.map(column => <td key={column} data-selected={selected && selectedColumns.has(column)}>
                  {row[column] === null ? <em>NULL</em> : row[column] === "" ? '""' : row[column]}
                </td>)}
              </tr>;
            })}</tbody>
          </table>
        </div>
        {total > pageSize && <div className="query-review-options">
          <Button size="sm" disabled={!page} onClick={() => setPage(page - 1)}>Previous</Button>
          <span>Page {page + 1} of {Math.ceil(total / pageSize)}</span>
          <Button size="sm" disabled={offset + pageSize >= total} onClick={() => setPage(page + 1)}>Next</Button>
        </div>}
        {tooLarge && <p role="alert">Select fewer cells to stay under 20,000 characters.</p>}
      </>}
    </>}
  </Dialog>;
}
