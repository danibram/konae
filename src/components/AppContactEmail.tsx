import { Mail } from "lucide-react";
import { useEffect, useRef, useState, type FormEvent } from "react";
import { isSettingChanged, readContactEmail, setContactEmail, type ContactEmailState } from "../deployments/client";
import { useLoadingHold } from "./loading-hold";
import { isSignedOutError } from "./owner-session";
import { Badge, Button, Field, Input, LoadingBlock } from "./ui";

export function missingContactSentence(state: ContactEmailState | null) {
  if (!state || state.contactEmail || state.ownerNotices.length === 0) return null;
  return `${state.ownerNotices.join(", ")} ${state.ownerNotices.length === 1 ? "sends" : "send"} a notice to the owner, but this app has no contact email, so no notice is sent.`;
}

export function AppContactEmail({ deploymentId, onSignedOut }: { deploymentId: string; onSignedOut: () => void }) {
  const [state, setState] = useState<ContactEmailState | null>(null);
  const [email, setEmail] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [reload, setReload] = useState(0);
  const errorRef = useRef<HTMLParagraphElement>(null);
  const alive = useRef(true);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  useEffect(() => { if (error) errorRef.current?.focus(); }, [error]);
  useEffect(() => {
    let current = true;
    setError("");
    readContactEmail(deploymentId).then((value) => {
      if (!current) return;
      setState(value);
      setEmail(value.contactEmail ?? "");
    }, (cause) => {
      if (!current) return;
      setError(cause instanceof Error ? cause.message : String(cause));
      if (isSignedOutError(cause)) onSignedOut();
    });
    return () => { current = false; };
  }, [deploymentId, reload, onSignedOut]);

  const save = async (next: string | null) => {
    if (busy) return;
    setBusy(true);
    setError("");
    setNotice("");
    let awaitingObservation = false;
    try {
      const written = await setContactEmail(deploymentId, next, state?.contactEmail ?? null);
      awaitingObservation = true;
      const readBack = await readContactEmail(deploymentId);
      if (!alive.current) return;
      if (readBack.deploymentId !== written.deploymentId || readBack.deploymentId !== deploymentId) {
        throw new Error("The contact email does not show the change yet. Reload the app settings and check it again.");
      }
      awaitingObservation = false;
      setState(readBack);
      setEmail(readBack.contactEmail ?? "");
      if (readBack.contactEmail !== written.contactEmail) {
        throw new Error("The contact email does not show the change yet. Reload the app settings and check it again.");
      }
      setNotice(readBack.contactEmail ? "Saved." : "Contact email removed.");
    } catch (cause) {
      if (!alive.current) return;
      if (awaitingObservation) setState(null);
      if (isSettingChanged(cause)) {
        try {
          const readBack = await readContactEmail(deploymentId);
          if (alive.current) { setState(readBack); setEmail(readBack.contactEmail ?? ""); }
        } catch (readError) {
          if (alive.current) {
            setState(null);
            if (isSignedOutError(readError)) onSignedOut();
          }
        }
      }
      setError(cause instanceof Error ? cause.message : String(cause));
      if (isSignedOutError(cause)) onSignedOut();
    } finally { if (alive.current) setBusy(false); }
  };

  const submit = (event: FormEvent) => {
    event.preventDefault();
    const trimmed = email.trim();
    if (trimmed && trimmed !== state?.contactEmail) void save(trimmed);
  };

  const missing = missingContactSentence(state);
  const pending = useLoadingHold(!state && !error);
  const kept = "It is kept in konae.json, so an export carries it.";
  return <section className="domain-step" aria-label="Contact email" aria-busy={busy || !state}>
    <header className="domain-heading"><Mail size={20} /><h3>Contact email</h3></header>
    {error && <p className="domain-error" role="alert" tabIndex={-1} ref={errorRef}>{error}</p>}
    {pending && <LoadingBlock label="Reading the contact email" rows={1} />}
    {!state && error && <Button onClick={() => setReload((value) => value + 1)}>Retry loading</Button>}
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
