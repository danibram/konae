import { byteSizeLabel } from "../lib/size";
import {
  File,
  FileImage, HardDriveUpload, Plug, ShieldCheck, Users } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { DatabaseAdminHost, MiniAppRuntimeHost, StoredFile } from "../runtime/host";
import { actionsForDisplay, routeCallers } from "../kernel/actions";
import { Button, Card, EmptyState as UiEmptyState, Field, Select, TabBar } from "./ui";
import { DatabaseStudio } from "./DatabaseStudio";
import { PreviewActorPicker } from "./PreviewActorPicker";
import { AppUsersView, OpenAccessFields } from "./AppUsersView";
import { IntegrationsView } from "./IntegrationsView";
import { actionSentence, actionTitle, deployReadiness } from "./action-readiness";

export type AuthView = "rules" | "users" | "integrations";

export const previewUploadsNote =
  "Files the preview uploads stay in this browser. They do not publish, and Export does not take them. A file every page shows, such as a logo, goes under public/ in Files.";

type Props = {
  view: "database" | "files" | "auth";
  host: MiniAppRuntimeHost;
  onEditSchema: () => void;
  onExportDatabase: () => void;
  onFilesChanged: () => void;
  deployedDatabase?: DatabaseAdminHost;
  databaseTarget?: "local" | "deployed";
  deployedLabel?: string;
  onDatabaseTargetChange?: (target: "local" | "deployed") => void;
  actionsSource?: string;
  onSetAccess?: (name: string, access: "anonymous" | "authenticated") => void;
  visibility?: "public" | "private";
  onSetVisibility?: (visibility: "public" | "private") => void;
  projectId?: string;
  appName: string;
  ownerEmail?: string;
  isFormTemplate: boolean;
  deployment?: { id: string; url: string; visibility: "public" | "private" };
  onTestAccounts?: () => void;
  authView?: AuthView;
  onAuthViewChange?: (view: AuthView) => void;
  inviteFocus?: number;
  accessUndeployed?: boolean;
  onDeploy?: () => void;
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
        onTargetChange={props.deployedDatabase ? props.onDatabaseTargetChange : undefined}
      />
    );
  }
  if (props.view === "files") return <FilesPanel {...props} />;
  return <AuthPanel {...props} />;
}

function FilesPanel({ host, onFilesChanged, deployment }: Props) {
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
    <section className="cap-workspace" aria-label="Uploads">
      {files.length > 0 && <p className="preview-uploads-context">Test uploads, kept in this browser. The published app keeps its own.{deployment && <> <a href={deployment.url} target="_blank" rel="noreferrer">Open the published app</a></>}</p>}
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

function AuthPanel(props: Props) {
  const [ownView, setOwnView] = useState<AuthView>("rules");
  const view = props.authView ?? ownView;
  const show = (next: AuthView) => { setOwnView(next); props.onAuthViewChange?.(next); };
  return (
    <section className="cap-workspace" aria-label="Access">
      <TabBar
        label="Access views"
        className="auth-tabs"
        value={view}
        onChange={show}
        items={[
          { id: "rules", label: "Rules", icon: <ShieldCheck size={13} aria-hidden="true" /> },
          { id: "users", label: "Users", icon: <Users size={13} aria-hidden="true" /> },
          { id: "integrations", label: "Integrations", icon: <Plug size={13} aria-hidden="true" /> },
        ]}
      />
      {view === "users" && <AppUsersView
        projectId={props.projectId} deploymentId={props.deployment?.id} deploymentUrl={props.deployment?.url}
        visibility={props.deployment?.visibility ?? props.visibility ?? "private"}
        appName={props.appName} ownerEmail={props.ownerEmail} isFormTemplate={props.isFormTemplate}
        openAccess={false} inviteFocus={props.inviteFocus}
      />}
      {view === "integrations" && props.projectId && <IntegrationsView projectId={props.projectId} deploymentId={props.deployment?.id} deploymentUrl={props.deployment?.url} actionsSource={props.actionsSource} />}
      {view === "rules" && <RulesView {...props} />}
    </section>
  );
}

function RulesView({ host, onFilesChanged, actionsSource, onSetAccess, visibility = "private", onSetVisibility, deployment, accessUndeployed, onTestAccounts }: Props) {
  const refusal = actionsSource ? deployReadiness({ files: { "actions.json": actionsSource } }).refusal : null;
  const actions = actionsForDisplay(actionsSource);
  return (
    <div className="access-view rules-view">
      {deployment && <p className="access-note">The live app is {deployment.visibility}.{deployment.visibility !== visibility && ` It will become ${visibility} when you deploy.`}</p>}
      {deployment && accessUndeployed && <p className="access-note access-saved" role="status">Saved. It applies to the live app when you deploy.</p>}
      <Card className="access-card" role="group" aria-label="Who can open the app">
        <h3>Page access on deploy</h3>
        <OpenAccessFields visibility={visibility} onSetVisibility={onSetVisibility} />
      </Card>
      <Card className="access-card" role="group" aria-label="Who can run each action">
        <h3>Who can run each action on deploy</h3>
        {actions.length > 0 && <p className="access-note">These rules say who can run an action. To see which rows it returns, add a test row as Alice and check what Bob can see. {onTestAccounts && <button type="button" className="link-button" onClick={onTestAccounts}>Test with two accounts</button>}</p>}
        {visibility === "private" && actions.length > 0 && <p className="access-note">People need an app account to use this private app.</p>}
        {refusal && <p className="cap-error">actions.json does not parse, so no rule can be shown or changed here. {refusal}</p>}
        {actions.length > 0 && <ul className="rule-list">
          {actions.map((action) => {
            const title = actionTitle(action.name);
            const editable = visibility === "public" && action.access !== "scheduled" && !action.schedule
              && !(action.http && routeCallers(action.http, visibility));
            const needsAccount = action.bindings.some((binding) => binding.source === "actor");
            return <li key={action.name}>
              <div className="rule-text">
                <strong>{title}</strong>
                <span>{actionSentence(action, visibility)}</span>
              </div>
              {editable && <Select
                aria-label={`Who can ${title.toLowerCase()}`}
                value={action.access === "anonymous" ? "anonymous" : "authenticated"}
                onChange={(event) => onSetAccess?.(action.name, event.target.value === "anonymous" ? "anonymous" : "authenticated")}
              >
                <option value="anonymous">{needsAccount ? "The action still requires sign-in" : "Anyone"}</option>
                <option value="authenticated">A signed-in person</option>
              </Select>}
            </li>;
          })}
        </ul>}
        {deployment && !accessUndeployed && <p className="access-note">{appliesOnDeployRules}</p>}
      </Card>
      <Card className="access-card" role="group" aria-label="Preview as">
        <h3>Preview as</h3>
        <PreviewActorPicker host={host} label="Preview user" onChange={onFilesChanged} />
        <p className="access-note">Preview uses test accounts and skips the private sign-in page. Open the published address in a private browser window to check who can enter.</p>
      </Card>
    </div>
  );
}

const appliesOnDeployRules = "A rule runs in the preview at once and on the live app when you deploy.";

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
