import { FolderOpen, RefreshCw } from "lucide-react";
import { useCallback, useState } from "react";
import { listPublishedFiles, type PublishedFile, type PublishedFiles } from "../deployments/client";
import { byteSizeLabel } from "../lib/size";
import { message, observeRequest } from "./access-requests";
import { formatDate } from "./app-access";
import { Button, EmptyState, LoadingBlock } from "./ui";
import { settingsPath } from "./settings-sections";
import { useAccessList } from "./use-access-list";
import "./app-access.css";

export function whoReads(file: Pick<PublishedFile, "visibility" | "destination">, appVisibility: "public" | "private"): string {
  switch (file.visibility) {
    case "public": return appVisibility === "public" ? "Anyone with its link" : "Anyone with an account";
    case "app-users": return "Anyone with an account";
    case "destination": return `People allowed by ${file.destination}`;
    case "private": return "Only the person who uploaded it";
  }
}

export function PublishedUploads({ deploymentId, visibility, onSignedOut }: { deploymentId: string; visibility: "public" | "private"; onSignedOut: () => void }) {
  const read = useCallback(() => listPublishedFiles(deploymentId), [deploymentId]);
  const { list, setList, pending, error, setError, reload } = useAccessList<PublishedFiles>(read, onSignedOut);
  const [loadingMore, setLoadingMore] = useState(false);
  const more = () => {
    if (!list?.nextCursor || loadingMore) return;
    setLoadingMore(true);
    observeRequest(listPublishedFiles(deploymentId, list.nextCursor), (page) => {
      setList({ ...page, files: [...list.files, ...page.files] });
      setLoadingMore(false);
    }, (cause) => { setError(message(cause)); setLoadingMore(false); });
  };
  const failure = error && <div className="settings-error" role="alert">{error} <Button size="sm" onClick={reload}>Try again</Button></div>;
  if (!list) return failure || (pending ? <LoadingBlock label="Reading uploads" rows={4} className="panel-loading" /> : null);
  return <div className="published-uploads">
    {failure}
    {list.total === 0 ? <EmptyState icon={<FolderOpen size={24} />} title="No uploads yet" description={`Files that people add in the published app appear here. The app's page needs an upload form, which Describe can add. ${settingsPath("features")} has File storage, which turns uploads on or off.`} action={<Button onClick={reload}><RefreshCw size={14} /> Refresh</Button>} /> : <>
      <div className="published-uploads-head">
        <p>{list.total} {list.total === 1 ? "file" : "files"}, {byteSizeLabel(list.totalBytes)}</p>
        <Button size="sm" onClick={reload}><RefreshCw size={14} /> Refresh</Button>
      </div>
      <div className="access-table-wrap" tabIndex={0} role="region" aria-label="Published uploads">
        <table className="access-table">
          <thead><tr><th scope="col">File</th><th scope="col">Size</th><th scope="col">Uploaded by</th><th scope="col">Who can open it</th><th scope="col">Added</th></tr></thead>
          <tbody>{list.files.map((file) => <tr key={file.id}>
            <td className="published-upload-name">{file.name}</td>
            <td>{byteSizeLabel(file.size)}</td>
            <td>{file.uploadedByEmail ?? (file.uploadedBy ? <>An account without email<small className="access-user-id">{file.uploadedBy}</small></> : "Unknown")}</td>
            <td>{whoReads(file, visibility)}</td>
            <td className="access-date">{formatDate(file.createdAt / 1000)}</td>
          </tr>)}</tbody>
        </table>
      </div>
      {list.nextCursor && <Button loading={loadingMore} onClick={more}>Show more</Button>}
    </>}
  </div>;
}
