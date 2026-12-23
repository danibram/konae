import { byteSizeLabel } from "../lib/size";
import {
  File,
  FileImage, HardDriveUpload } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { DatabaseAdminHost, MiniAppRuntimeHost, StoredFile } from "../runtime/host";
import { Button, EmptyState as UiEmptyState, Field, Segmented, Select } from "./ui";
import { PublishedUploads } from "./PublishedUploads";
import { DatabaseStudio } from "./DatabaseStudio";

export const previewUploadsNote =
  "Files the preview uploads stay in this browser. They do not publish, and Export does not take them. A file every page shows, such as a logo, goes under public/ in Files.";

type Props = {
  view: "database" | "files";
  host: MiniAppRuntimeHost;
  onEditSchema: () => void;
  onExportDatabase: () => void;
  onFilesChanged: () => void;
  deployedDatabase?: DatabaseAdminHost;
  databaseTarget?: "local" | "deployed";
  deployedLabel?: string;
  maintenance?: boolean;
  onDatabaseTargetChange?: (target: "local" | "deployed") => void;
  projectId?: string;
  onSignedOut: () => void;
  deployment?: { id: string; url: string; visibility: "public" | "private" };
};

export function CapabilityWorkspace(props: Props) {
  if (props.view === "database") {
    return (
      <DatabaseStudio
        key={JSON.stringify([props.projectId, props.databaseTarget, props.deployedLabel])}
        host={props.databaseTarget === "deployed" && props.deployedDatabase ? props.deployedDatabase : props.host}
        onEditSchema={props.onEditSchema}
        onExportDatabase={props.onExportDatabase}
        target={props.databaseTarget}
        deployedLabel={props.deployedLabel}
        maintenance={props.maintenance}
        onTargetChange={props.deployedDatabase ? props.onDatabaseTargetChange : undefined}
      />
    );
  }
  return <UploadsPanel {...props} />;
}

function UploadsPanel(props: Props) {
  const { deployment, onSignedOut } = props;
  const [target, setTarget] = useState<"deployed" | "local">("deployed");
  if (!deployment) return <TestUploads {...props} />;
  return <section className="cap-workspace" aria-label="Uploads">
    <div className="uploads-target"><Segmented label="Which uploads" value={target} onChange={setTarget} options={[{ value: "deployed", label: "Live app" }, { value: "local", label: "Test files in this browser" }]} /></div>
    {target === "deployed" ? <PublishedUploads key={deployment.id} deploymentId={deployment.id} visibility={deployment.visibility} onSignedOut={onSignedOut} /> : <TestUploads {...props} />}
  </section>;
}

function TestUploads({ host, onFilesChanged, deployment }: Props) {
  const [files, setFiles] = useState<StoredFile[]>(host.getFiles());
  const [error, setError] = useState("");
  const [actor, setActor] = useState(host.getPreviewActor());
  const inputRef = useRef<HTMLInputElement>(null);
  useEffect(() => host.subscribeFiles(setFiles), [host]);
  useEffect(() => host.subscribeSession(() => setActor(host.getPreviewActor())), [host]);

  const upload = async (file?: globalThis.File) => {
    if (!file) return;
    setError("");
    try {
      const dataUrl = await readFile(file);
      await host.handle("files.upload", { name: file.name, type: file.type, size: file.size, dataUrl });
      setFiles(host.getFiles());
      onFilesChanged();
    } catch (cause) {
      setError(cause instanceof Error && cause.message === "authentication-required" ? "Choose a preview user before uploading." : cause instanceof Error ? cause.message : String(cause));
    }
  };

  return (
    <section className="cap-workspace" aria-label={deployment ? "Test uploads" : "Uploads"}>
      {files.length > 0 && <p className="preview-uploads-context">Test uploads, kept in this browser. The published app keeps its own.</p>}
      <div className="preview-upload-actor"><Field label="Upload as" help={actor === "guest" ? "A signed-out visitor cannot upload. Owner sign-in is separate from the app's users." : "Files you upload belong to this preview user."}><Select value={actor} onChange={(event) => { host.setPreviewActor(event.target.value as "guest" | "alice" | "bob"); setError(""); onFilesChanged(); }}><option value="guest">Signed out</option><option value="alice">Alice</option><option value="bob">Bob</option></Select></Field></div>
      <input ref={inputRef} className="sr-only" type="file" disabled={actor === "guest"} onChange={(event) => { void upload(event.target.files?.[0]); event.target.value = ""; }} />
      {files.length > 0 && (
        <div className="files-summary">
          <span>{files.length} upload{files.length === 1 ? "" : "s"}</span>
          <span>{byteSizeLabel(files.reduce((sum, file) => sum + file.size, 0))}</span>
          <Button variant="primary" className="files-upload" disabled={actor === "guest"} onClick={() => inputRef.current?.click()}><HardDriveUpload size={13} /> Upload file</Button>
        </div>
      )}
      {error && <div className="cap-error" role="alert">{error}</div>}
      <div className="file-grid">
        {files.length === 0 ? <EmptyState onUpload={() => inputRef.current?.click()} disabled={actor === "guest"} reason={actor === "guest" ? "Choose Alice or Bob under Upload as to upload a file." : undefined} text={previewUploadsNote} /> : files.map((file) => (
          <article key={file.id} className="file-card">
            <div className="file-preview">{file.type.startsWith("image/") ? <img src={file.url} alt="" /> : <File size={27} />}</div>
            <div><strong>{file.name}</strong><small>{byteSizeLabel(file.size)} · {file.type || "unknown"}</small></div>
          </article>
        ))}
      </div>
    </section>
  );
}

function EmptyState({ text, onUpload, disabled, reason }: { text: string; onUpload: () => void; disabled?: boolean; reason?: string }) {
  const reasonId = "upload-disabled-reason";
  return <UiEmptyState className="cap-empty" icon={<FileImage size={26} />} title="No files yet" description={text} action={<div className="cap-empty-action">
    <Button variant="primary" disabled={disabled} aria-describedby={reason ? reasonId : undefined} onClick={onUpload}><HardDriveUpload size={15} /> Upload file</Button>
    {reason && <p id={reasonId} className="cap-empty-reason">{reason}</p>}
  </div>} />;
}

function readFile(file: globalThis.File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(reader.error);
    reader.onload = () => resolve(String(reader.result));
    reader.readAsDataURL(file);
  });
}
