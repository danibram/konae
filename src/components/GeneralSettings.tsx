import type { FormEvent } from "react";
import { Trash2 } from "lucide-react";
import { AppMaintenance } from "./AppMaintenance";
import { AppContactEmail } from "./AppContactEmail";
import { useSettingsDraft } from "./settings-drafts";
import { Button, Field, Input } from "./ui";

type Props = {
  projectId: string;
  name: string;
  liveName?: string;
  otherNames: string[];
  save: { pending: boolean; error: string };
  onRename: (name: string) => void;
  onDeploy: () => void;
  deploymentId?: string;
  onMaintenance: (on: boolean) => void;
  onDelete: () => void;
  onSignedOut: () => void;
};

const MAX_NAME = 80;

export function nameProblem(value: string, otherNames: string[]): string {
  const name = value.trim();
  if (!name) return "Give the app a name.";
  if (otherNames.some((other) => other.toLowerCase() === name.toLowerCase())) return `You already have an app called ${name}.`;
  return "";
}

export function GeneralSettings({ projectId, name, liveName, otherNames, save, onRename, onDeploy, deploymentId, onMaintenance, onDelete, onSignedOut }: Props) {
  const [draft, setDraft] = useSettingsDraft<string>(projectId, "general", "name");
  const value = draft ?? name;
  const problem = draft === undefined ? "" : nameProblem(value, otherNames);
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (draft === undefined || problem) return;
    onRename(value.trim());
    setDraft(undefined);
  };
  return <>
    <section className="domain-step" aria-label="App name">
      <form className="domain-form" onSubmit={submit}>
        <Field label="Name" help={problem || `People see it on the sign-in page and in the app's emails. Up to ${MAX_NAME} characters.`}>
          <Input value={value} maxLength={MAX_NAME} aria-invalid={Boolean(problem) || undefined} autoComplete="off" onChange={(event) => setDraft(event.target.value === name ? undefined : event.target.value)} />
        </Field>
        {draft !== undefined && <div className="settings-actions">
          <Button type="submit" variant="primary" disabled={Boolean(problem)}>Rename</Button>
          <Button onClick={() => setDraft(undefined)}>Discard</Button>
          <span>Not saved yet</span>
        </div>}
      </form>
      <p className="settings-saved" role="status">{save.error ? "" : save.pending ? "Saving…" : liveName !== undefined && liveName !== name ? `Konae now calls it ${name}. The live app is still called ${liveName} until you deploy.` : ""}</p>
      {!save.pending && liveName !== undefined && liveName !== name && <div className="settings-actions"><Button onClick={onDeploy}>Review and deploy</Button></div>}
      {save.error && <p className="settings-error" role="alert">{save.error}</p>}
    </section>
    {deploymentId
      ? <AppContactEmail projectId={projectId} deploymentId={deploymentId} onSignedOut={onSignedOut} />
      : <section className="domain-step" aria-label="Contact email"><h3>Contact email</h3><p>The app sends its notices to your account's email after the first deploy. You can change that address here afterwards.</p></section>}
    {deploymentId && <AppMaintenance deploymentId={deploymentId} onChange={onMaintenance} onSignedOut={onSignedOut} />}
    <section className="domain-step" aria-label="Delete">
      <header className="domain-heading"><Trash2 size={20} /><h3>Delete</h3></header>
      <p>{deploymentId ? "Stops the app's address and removes everyone's access, yours included. The installation keeps the data, but you cannot open it again. Put the app in maintenance instead if you want it back later." : "Removes the app and its files from your account."}</p>
      <Button variant="danger" onClick={onDelete}>Delete the app…</Button>
    </section>
  </>;
}
