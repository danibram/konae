import { Download } from "lucide-react";
import { useRef, useState } from "react";
import { message as errorText } from "./access-requests";
import { Button, Dialog, Field, Input } from "./ui";
import "./project-list.css";

export function DeleteProjectDialog({ project, published, onClose, onDelete, onDeleted, onExport, exporting = false }: {
  project: { name: string };
  published: boolean;
  onClose: () => void;
  onDelete: (name: string) => Promise<void>;
  onDeleted: (name: string) => void;
  onExport?: () => void;
  exporting?: boolean;
}) {
  const [typed, setTyped] = useState("");
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState("");
  const field = useRef<HTMLInputElement>(null);
  const close = () => { if (busy) return; onClose(); };
  const matches = typed === project.name;
  const submit = async () => {
    if (!matches) return;
    setBusy(true);
    setFailure("");
    try {
      await onDelete(typed);
      onDeleted(project.name);
      onClose();
    } catch (error) {
      setFailure(errorText(error));
      setBusy(false);
    }
  };
  const keep = published && onExport
    ? <Button onClick={onExport} disabled={busy || exporting} loading={exporting}><Download size={14} aria-hidden="true" /> Export first</Button>
    : null;
  return <Dialog
    open
    title={`Delete ${project.name}`}
    description={published
      ? "This app is published. Deleting it stops its address and closes it to everyone, you included. The installation keeps its stored data, but you cannot open it again from here. Export the app folder first to keep a copy."
      : "This removes the app and its files from your account. You cannot open it again from here."}
    initialFocus={field}
    onClose={close}
    footer={<>
      {keep && <span className="project-delete-keep">{keep}</span>}
      <Button onClick={close} disabled={busy}>Cancel</Button>
      <Button variant="danger" type="submit" form="delete-project" disabled={!matches} loading={busy}>Delete app</Button>
    </>}
  >
    <form id="delete-project" className="ui-dialog-body" onSubmit={(event) => { event.preventDefault(); void submit(); }}>
      <Field label={`Type ${project.name} to confirm`}>
        <Input ref={field} value={typed} onChange={(event) => setTyped(event.target.value)} aria-invalid={failure ? true : undefined} maxLength={80} autoComplete="off" />
      </Field>
      {failure && <p className="project-delete-failure" role="alert">{failure}</p>}
    </form>
  </Dialog>;
}
