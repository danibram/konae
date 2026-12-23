import { Upload } from "lucide-react";
import { useRef, useState } from "react";
import { importFolder, type ImportReplace, type ImportResult } from "../deployments/import";
import type { SchemaChange } from "../deployments/release";
import { readAppFolder, type ImportedFolder } from "../lib/import-folder";
import { isSignedOutError } from "./owner-session";
import { useConfirm } from "./useConfirm";
import { Button, Radio } from "./ui";

const choices: { value: ImportReplace; label: string; help: string }[] = [
  { value: "both", label: "Sources and data", help: "Publish the folder's app/ and dist/, and replace the database, accounts, files and Usage." },
  { value: "sources", label: "Sources only", help: "Publish the folder's app/ and dist/. The data stays." },
  { value: "data", label: "Data only", help: "Replace the database, accounts, files and Usage. The published sources stay." },
];

type Props = {
  deploymentId: string;
  project: { id: string; name: string; slug: string };
  visibility: "public" | "private";
  onImported: () => void;
  onSignedOut: () => void;
};

export function AppImport({ deploymentId, project, visibility, onImported, onSignedOut }: Props) {
  const [folder, setFolder] = useState<{ name: string; read: ImportedFolder } | null>(null);
  const [replace, setReplace] = useState<ImportReplace>("both");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [losses, setLosses] = useState<SchemaChange | null>(null);
  const [done, setDone] = useState<Extract<ImportResult, { imported: true }> | null>(null);
  const errorRef = useRef<HTMLParagraphElement>(null);
  const fileRef = useRef<HTMLInputElement>(null);

  const choose = async (file: File | undefined) => {
    setError(""); setLosses(null); setDone(null); setFolder(null);
    if (!file) return;
    try {
      const read = readAppFolder(new Uint8Array(await file.arrayBuffer()));
      setFolder({ name: file.name, read });
      if (!read.data.database) setReplace("sources");
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
      errorRef.current?.focus();
    }
  };

  const run = async (confirmSchema?: string) => {
    if (!folder || busy) return;
    setBusy(true); setError(""); setDone(null);
    try {
      const result = await importFolder({ folder: folder.read, replace, deploymentId, project, visibility, confirmSchema });
      if (!result.imported) setLosses(result.schema);
      else { setLosses(null); setDone(result); }
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
      if (isSignedOutError(cause)) onSignedOut();
    } finally { setBusy(false); }
  };

  const confirm = useConfirm(onSignedOut);
  const ask = () => {
    if (!folder) return;
    const other = folder.read.settings.name !== project.name;
    const what = replace === "sources" ? "pages and rules" : replace === "data" ? "rows, accounts, files and Usage" : "pages, rules, rows, accounts, files and Usage";
    confirm.ask({
      title: `Replace ${project.name}?`,
      description: `${other ? `This folder comes from another app, ${folder.read.settings.name}. ` : ""}The live app's ${what} become the ones in ${folder.name}. Konae backs up what it replaces first. The addresses, secrets, API keys and who can create an account stay as they are here.`,
      action: other ? `Replace with ${folder.read.settings.name}` : "Replace",
      run: () => run(),
    });
  };

  const hasData = Boolean(folder?.read.data.database);
  return <section className="domain-step" aria-label="Import" aria-busy={busy}>
    <header className="domain-heading"><Upload size={20} /><h3>Import</h3></header>
    <p>Choose the .tar file from Export. Konae backs up what you replace. You can restore it from Backups in the Data panel. Import replaces rows without merging them.</p>
    <div className="import-file">
      <span>App folder</span>
      <input ref={fileRef} type="file" accept=".tar,application/x-tar" hidden disabled={busy} onChange={(event) => void choose(event.target.files?.[0])} />
      <Button disabled={busy} onClick={() => fileRef.current?.click()}>Choose a .tar</Button>
      <span className="import-file-name">{folder?.name ?? "No file selected"}</span>
    </div>
    {folder && <>
      <p>{folder.name}: {folder.read.settings.name}, {Object.keys(folder.read.sources.files).length} source files{hasData ? ", with data" : ", without data"}.</p>
      <fieldset className="import-choices" disabled={busy}>
        <legend>Replace</legend>
        {choices.map((choice) => <Radio key={choice.value} name="import-replace" value={choice.value} checked={replace === choice.value} disabled={choice.value !== "sources" && !hasData}
          onChange={() => { setReplace(choice.value); setLosses(null); setDone(null); }}
          label={<span><strong>{choice.label}</strong> <small>{choice.help}</small></span>} />)}
      </fieldset>
      {replace !== "sources" && <p>Accounts missing from the imported data lose access. Matching accounts keep their current passwords and passkeys. Suspended accounts stay suspended. Pending invitations and enrollment links stop working, so send them again after the import.</p>}
      {replace !== "sources" && folder.read.settings.signInMethods?.includes("passkey") && <p>Passkeys work only on their original hostname. Plan how people will sign in if this app uses another address.</p>}
      {!losses && <Button variant="primary" loading={busy} onClick={ask}>Import</Button>}
    </>}
    {losses && <section className="domain-confirm" aria-label="Confirm data loss">
      <h4>This import deletes data</h4>
      <ul>{losses.losses.map((loss) => <li key={loss.sentence}>{loss.sentence}</li>)}</ul>
      <div className="domain-actions">
        <Button onClick={() => setLosses(null)} disabled={busy}>Keep the data</Button>
        <Button variant="danger" loading={busy} onClick={() => void run(losses.confirmation ?? undefined)}>Import and delete</Button>
      </div>
    </section>}
    {confirm.dialog}
    {error && <p className="domain-error" role="alert" tabIndex={-1} ref={errorRef}>{error}</p>}
    {done && <div className="domain-notice" role="status">
      <p>Imported {done.replace === "both" ? "the sources and the data" : done.replace === "sources" ? "the sources" : "the data"}. Backup "{done.backup.label}" from {new Date(done.backup.createdAt).toLocaleString()} holds what it replaced.</p>
      {done.passkeyNotice && <p>{done.passkeyNotice}</p>}
      <Button onClick={onImported}>Reload the editor</Button>
    </div>}
  </section>;
}
