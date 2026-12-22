import { Mail } from "lucide-react";
import { useCallback, useState, type FormEvent } from "react";
import { readContactEmail, setContactEmail, type ContactEmailState } from "../deployments/client";
import { setSettingsDraft, useTextDraft } from "./settings-drafts";
import { usePublishedSetting } from "./use-published-setting";
import { Badge, Button, Field, Input, LoadingBlock } from "./ui";

export function missingContactSentence(state: ContactEmailState | null) {
  if (!state || state.contactEmail || state.ownerNotices.length === 0) return null;
  return `${state.ownerNotices.join(", ")} ${state.ownerNotices.length === 1 ? "sends" : "send"} a notice to the owner, but this app has no contact email, so no notice is sent.`;
}

export function AppContactEmail({ projectId, deploymentId, onSignedOut }: { projectId: string; deploymentId: string; onSignedOut: () => void }) {
  const [notice, setNotice] = useState("");
  const forgetTyped = useCallback((_: ContactEmailState | null, source: "load" | "write") => {
    if (source === "write") setSettingsDraft(projectId, "general", "contact-email", undefined);
  }, [projectId]);
  const { state, busy, pending, error, errorRef, save: saveSetting, setError, retry } =
    usePublishedSetting(deploymentId, readContactEmail, onSignedOut, { onRead: forgetTyped });
  const [email, setEmail] = useTextDraft(projectId, "general", "contact-email", state?.contactEmail ?? "");

  const save = (next: string | null) => {
    if (busy) return;
    setNotice("");
    const notObserved = "The contact email does not show the change yet. Reload the editor and check it again.";
    return saveSetting(
      () => setContactEmail(deploymentId, next, state?.contactEmail ?? null),
      {
        prepare(observed, written) {
          if (observed.deploymentId !== written.deploymentId || observed.deploymentId !== deploymentId) {
            throw new Error(notObserved);
          }
          return observed;
        },
        confirm(observed, written) {
          if (observed.contactEmail !== written.contactEmail) throw new Error(notObserved);
          setNotice(observed.contactEmail ? "Saved." : "Contact email removed.");
        } });
  };

  const submit = (event: FormEvent) => {
    event.preventDefault();
    const trimmed = email.trim();
    if (trimmed && trimmed !== state?.contactEmail) void save(trimmed);
  };

  const missing = missingContactSentence(state);
  const kept = "It is kept in konae.json, so an export carries it.";
  return <section className="domain-step" aria-label="Contact email" aria-busy={busy || !state}>
    <header className="domain-heading"><Mail size={20} /><h3>Contact email</h3></header>
    {error && <p className="domain-error" role="alert" tabIndex={-1} ref={errorRef}>{error}</p>}
    {pending && <LoadingBlock label="Reading the contact email" rows={1} />}
    {!state && error && <Button onClick={retry}>Retry loading</Button>}
    {state && !pending && <>
      {missing && <div className="domain-status"><Badge tone="warning">Notices not sent</Badge></div>}
      <p>{missing ?? (state.contactEmail ? `Notices to the owner go to ${state.contactEmail}. ${kept}` : `Where the app sends a notice to its owner. ${kept}`)}</p>
      <form onSubmit={submit} className="domain-form">
        <Field label="Email" help="Publishing keeps this address. A publish from an app folder with an older address does not replace it.">
          <Input type="email" value={email} onChange={(event) => { setEmail(event.target.value); setNotice(""); setError(""); }} autoCapitalize="none" autoCorrect="off" spellCheck={false} autoComplete="email" placeholder="owner@example.org" disabled={busy} />
        </Field>
        <div className="domain-actions">
          <Button type="submit" variant="primary" loading={busy} disabled={!email.trim() || email.trim() === state.contactEmail}>{state.contactEmail ? "Change email" : "Save email"}</Button>
          {state.contactEmail && <Button variant="danger" disabled={busy} onClick={() => void save(null)}>Remove email</Button>}
        </div>
      </form>
      {notice && <p className="domain-notice" role="status">{notice}</p>}
    </>}
  </section>;
}
