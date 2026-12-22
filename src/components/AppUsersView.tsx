import { AccountPasskeyDialog } from "./AccountPasskeyDialog";
import { platformAccessHref } from "./owner-session";
import { MailWarning, RefreshCw, Send, TriangleAlert, Users } from "lucide-react";
import { useCallback, useEffect, useId, useRef, useState, type ReactNode } from "react";
import {
  HostedDatabaseClient, readModules, setModule, type ModuleRead, createAppInvitations, listAppInvitations, listAppUsers, readMailStatus, readSignInMethods, readSignupPolicy, resendAppInvitation, resumeAppUser,
  revokeAppInvitation, enterAsAppUser, saveSignInMethods, saveSignupPolicy, setGoogleClientPart, signupModes, suspendAppUser, GOOGLE_CLIENT_ID, GOOGLE_CLIENT_SECRET,
  type AppInvitation, type AppUser, type AppUserState, type InvitationResult, type MailStatus, type SignInMethods, type SignupMode, type SignupPolicy,
} from "../deployments/client";
import type { DeploymentVisibility } from "../deployments/manifest";
import {
  batchKey, expiryText, formatDate, invitationResultMessage, invitationView, mailReadiness, parseEmailBatch, signupModeCopy,
  userStateView, visibilityCopy, MAX_INVITATION_BATCH, type PendingBatch } from "./app-access";
import { CopyLine } from "./IntegrationsView";
import { googleRefusal, redirectUriLabel, type GoogleField } from "./app-access";
import { Badge, Button, Card, EmptyState, Field, Input, LoadingBlock, Select, Switch, Textarea } from "./ui";
import { useAccessList } from "./use-access-list";
import { useLoadingHold } from "./loading-hold";
import { message, observeRequest, signedOut, useAccessAction } from "./access-requests";
import { useConfirm } from "./useConfirm";
import { PersonalEnrollment } from "./PersonalEnrollment";
import "./app-access.css";

type Props = {
  projectId?: string;
  deploymentId?: string;
  visibility: DeploymentVisibility;
  onSetVisibility?: (visibility: DeploymentVisibility) => void;
  openAccess?: boolean;
  inviteFocus?: number;
  appName?: string;
  ownerEmail?: string;
  deploymentUrl?: string;
  isFormTemplate?: boolean;
};

const PAGE = 25;

export const appliesOnDeploy = "It applies to the live app when you deploy.";

export function OpenAccessFields({ visibility, onSetVisibility }: Pick<Props, "visibility" | "onSetVisibility">) {
  const deploymentTiming = appliesOnDeploy;
  if (!onSetVisibility) return <>
    <div className="rule-text"><strong>Who can open the app</strong><span>{visibilityCopy[visibility].sentence} {deploymentTiming}</span></div>
  </>;
  return <>
    <Field label="Who can open the app" help={`${visibilityCopy[visibility].sentence} ${deploymentTiming}`}>
      <Select value={visibility} disabled={!onSetVisibility} onChange={(event) => onSetVisibility?.(event.target.value === "private" ? "private" : "public")}>
        <option value="public">Anyone with the link</option>
        <option value="private">People with an app account</option>
      </Select>
    </Field>
  </>;
}


function SignedOut() {
  return <p className="access-note">Sign in with <a href={platformAccessHref(window.location.pathname)}>owner sign-in</a> to manage this app's accounts.</p>;
}

export function AppUsersView({ appName, ownerEmail, deploymentUrl, isFormTemplate, projectId, deploymentId, visibility, onSetVisibility, openAccess = true, inviteFocus = 0 }: Props) {
  const [dialog, setDialog] = useState<AppUser | "create">();
  const [mail, setMail] = useState<MailStatus | null>(null);
  const [mailError, setMailError] = useState("");
  const [changed, setChanged] = useState(0);
  const [ownerSignedOut, setOwnerSignedOut] = useState(false);

  const [auth, setAuth] = useState<ModuleRead["modules"][string]["state"]>();
  const [passkeyOrigin, setPasskeyOrigin] = useState<string>();
  const loadAuth = useCallback((read: ModuleRead) => {
    const { state, current } = read.modules.auth;
    setAuth(state);
    setPasskeyOrigin((current as { passkeyOrigin?: string } | undefined)?.passkeyOrigin);
  }, []);
  const [readError, setReadError] = useState("");
  const [attempt, setAttempt] = useState(0);
  const [modeError, setModeError] = useState("");
  const onChanged = useCallback(() => setChanged((value) => value + 1), []);
  const onSignedOut = useCallback(() => setOwnerSignedOut(true), []);
  const { busy, run } = useAccessAction(onSignedOut, setModeError);
  const methods = (auth?.signInMethods ?? ["password"]) as SignInMethods["methods"];
  const personal = methods.length === 1 && methods[0] === "passkey";
  const optional = methods.includes("passkey") && !personal;

  useEffect(() => {
    setAuth(undefined);
    setReadError("");
    if (!deploymentId) return;
    return observeRequest(readModules(deploymentId), loadAuth, (cause) => {
      if (signedOut(cause)) onSignedOut();
      else setReadError(message(cause));
    });
  }, [deploymentId, attempt, onSignedOut, loadAuth]);

  const changeMode = (only: boolean) => run(async () => {
    if (!deploymentId || !auth) return;
    const signInMethods = only ? ["passkey"] : personal ? ["password"] :
      optional ? methods.filter((method) => method !== "passkey") : [...methods, "passkey"];
    const options = only ? { signInMethods, signupPolicy: { mode: "closed", allowlist: [] } } : { signInMethods };
    const after = await setModule(deploymentId, "auth", auth, undefined, options);
    const saved = after.modules.auth.state;
    loadAuth(after);
    onChanged();
    if (JSON.stringify(saved.signInMethods) !== JSON.stringify(signInMethods)) throw new Error("The sign-in methods changed. Check the current settings.");
  });

  useEffect(() => {
    if (!deploymentId || !auth?.on || personal) return;
    return observeRequest(readMailStatus(), setMail, (cause) => {
      if (signedOut(cause)) setOwnerSignedOut(true);
      else setMailError(message(cause));
    });
  }, [deploymentId, auth?.on, personal]);

  const readiness = mailError ? { ready: false, reason: `Could not read the mail status: ${mailError}` } : mailReadiness(mail);
  return (
    <section className="access-view" aria-label="App users">
      {openAccess && <OpenAccessFields visibility={visibility} onSetVisibility={onSetVisibility} />}
      {!deploymentId ? (
        <Card className="access-card">
          <EmptyState icon={<Users size={24} />} title="No app accounts yet" description="Choose who can create an account when you publish. Then invite people and manage their accounts here." />
        </Card>
      ) : ownerSignedOut ? <SignedOut /> : readError ? <div role="alert">{readError} <Button onClick={() => setAttempt((n) => n + 1)}>Retry</Button></div>
        : !auth ? <LoadingBlock label="Reading sign-in methods" rows={2} />
        : !auth.on ? <p className="access-note">Accounts are off for this app. Turn on Auth in App settings to use accounts.</p> : (
        <>
          <div className="access-intro">
            <strong>{appName || "Published app"}</strong>{ownerEmail && <> · Managing as {ownerEmail}</>}
            <p>Changes apply now. Inviting someone to use this app gives them no access to the editor.</p>
            {deploymentUrl && <a href={deploymentUrl} target="_blank" rel="noreferrer">Open app</a>}
          </div>
          {personal ? <Card className="access-card">
            <h3>Invite without email</h3>
            <p className="access-note">Only people you invite can join. Each person creates their own passkey on the app's site.</p>
            <PersonalEnrollment key={deploymentId} deploymentId={deploymentId} onChanged={onChanged} onSignedOut={onSignedOut} />
          </Card> : <>
            {!readiness.ready && <p className="access-mail" role="status"><MailWarning size={15} /><span>{readiness.reason}</span></p>}
            <InviteForm deploymentId={deploymentId} mailReady={readiness.ready} mailReason={readiness.reason} onInvited={onChanged} onSignedOut={onSignedOut} focusRequest={inviteFocus} />
            <InvitationList deploymentId={deploymentId} mailReady={readiness.ready} mailReason={readiness.reason} changed={changed} onChanged={onChanged} onSignedOut={onSignedOut} />
          </>}
          {dialog && <AccountPasskeyDialog deploymentId={deploymentId} signIn={{ methods }} mailReady={readiness.ready}
            user={dialog === "create" ? undefined : dialog} onClose={() => setDialog(undefined)}
            onChanged={() => { onChanged(); void readModules(deploymentId).then(loadAuth, (e) => setReadError(message(e))); }} />}
          <AccountList manage={setDialog} key={deploymentId} deploymentId={deploymentId} changed={changed} onSignedOut={onSignedOut} personal={personal} passkeyHost={passkeyOrigin ? new URL(passkeyOrigin).hostname : undefined} isFormTemplate={isFormTemplate} />
          {!personal && <Card className="access-card" role="group" aria-label="Who can join">
            <h3>Who can join</h3>
            <p className="access-note">Closing signup keeps existing accounts and pending invitations. Suspend an account or revoke an invitation to withdraw access.</p>
            <SignupPolicyControl deploymentId={deploymentId} onSignedOut={onSignedOut} onSaved={(policy) => { setAuth({ ...auth, signupPolicy: { mode: policy.mode, allowlist: policy.allowlist } }); onChanged(); }} />
          </Card>}
          <Card className="access-card">
            <h3>{personal ? "Passkeys only" : "Optional passkeys"}</h3>
            {passkeyOrigin && <p className="access-note">Passkeys work on {passkeyOrigin}. A new hostname requires a new passkey.</p>}
            {!personal && <>
              <p className="access-note">Customers with verified email can add a passkey after signing in. Their password, permissions and data stay the same. If signup skips email verification, customers must confirm their email through password recovery first. Turning this off stops passkey sign-in.</p>
              {optional && (passkeyOrigin || deploymentUrl) && <CopyLine label="Account settings" text={(passkeyOrigin || deploymentUrl || "").replace(/\/$/, "") + "/_konae/passkeys"} />}
              <Button loading={busy} onClick={() => void changeMode(false)}>{optional ? "Disable optional passkeys" : "Allow optional passkeys"}</Button>
            </>}
            {visibility === "private" && <details>
              <summary>Change how people join an empty app</summary>
              <p className="access-note">Requires no accounts or pending invitations and a dedicated HTTPS address or localhost subdomain. Switching to passkeys only closes signup and removes email and Google sign-in. To reset lost passkeys, confirm your Konae password or sign in again with Clerk.</p>
              <Button loading={busy} onClick={() => void changeMode(!personal)}>{personal ? "Use email and password" : "Close signup and use passkeys only"}</Button>
            </details>}
            {modeError && <div className="access-error" role="alert">{modeError} <Button size="sm" onClick={() => { setModeError(""); setAttempt((n) => n + 1); }}>Refresh</Button></div>}
          </Card>
          {!personal && projectId && <GoogleSignIn projectId={projectId} deploymentId={deploymentId} onSignedOut={onSignedOut} onSaved={(signInMethods) => setAuth({ ...auth, signInMethods })} />}
        </>
      )}
    </section>
  );
}

function SignupPolicyControl({ deploymentId, onSignedOut, onSaved }: { deploymentId: string; onSignedOut: () => void; onSaved: (policy: SignupPolicy) => void }) {
  const [policy, setPolicy] = useState<SignupPolicy | null>(null);
  const policyPending = useLoadingHold(!policy);
  const [{ mode, entries }, setDraft] = useState<{ mode: SignupMode; entries: string }>({ mode: "invitation", entries: "" });
  const [loadError, setLoadError] = useState("");
  const [error, setError] = useState("");
  const { busy: saving, run: savePolicy } = useAccessAction(onSignedOut, setError);
  const [saved, setSaved] = useState(false);

  useEffect(() => {
    setPolicy(null);
    return observeRequest(readSignupPolicy(deploymentId), (value) => {
      setPolicy(value);
      setDraft({ mode: value.mode, entries: value.allowlist.join("\n") });
    }, (cause) => {
      if (signedOut(cause)) onSignedOut();
      else setLoadError(message(cause));
    });
  }, [deploymentId, onSignedOut]);

  if (loadError) return <div className="access-error" role="alert">{loadError}</div>;
  if (!policy || policyPending) return <LoadingBlock label="Loading the signup policy" rows={2} />;

  const list = entries.split(/[\n,]/).map((entry) => entry.trim()).filter(Boolean);
  const unchanged = mode === policy.mode && (mode !== "allowlist" || list.join("\n") === policy.allowlist.join("\n"));
  const save = async () => {
    return savePolicy(async () => {
      setSaved(false);
      const next = await saveSignupPolicy(deploymentId, mode, mode === "allowlist" ? list : policy.allowlist);
      setPolicy(next);
      setDraft({ mode: next.mode, entries: next.allowlist.join("\n") });
      setSaved(true);
      onSaved(next);
    });
  };

  return <>
    <Field label="Who can create an app account" help={signupModeCopy[mode].sentence}>
      <Select value={mode} onChange={(event) => { const mode = event.target.value as SignupMode; setDraft((current) => ({ ...current, mode })); setSaved(false); }}>
        {signupModes.filter((value) => !signupModeCopy[value].advanced).map((value) => <option key={value} value={value}>{signupModeCopy[value].label}</option>)}
        <optgroup label="Advanced">
          {signupModes.filter((value) => signupModeCopy[value].advanced).map((value) => <option key={value} value={value}>{signupModeCopy[value].label}</option>)}
        </optgroup>
      </Select>
    </Field>
    {mode === "allowlist" && <Field label="Allowed emails and domains" help="One per line, for example ana@example.com or @example.com. Up to 100 entries. Without verified email, whoever signs up first with a listed address gets it.">
      <Textarea rows={4} value={entries} aria-invalid={Boolean(error) || undefined} onChange={(event) => { const entries = event.target.value; setDraft((current) => ({ ...current, entries })); setSaved(false); }} />
    </Field>}
    {error && <div className="access-error" role="alert">{error}</div>}
    <div className="access-actions">
      <Button variant="primary" size="sm" loading={saving} disabled={unchanged} onClick={() => void save()}>Save signup policy</Button>
      <span role="status">{saved ? "Saved. The published app uses it now." : ""}</span>
    </div>
  </>;
}

function GoogleSignIn({ projectId, deploymentId, onSignedOut, onSaved }: { onSaved: (methods: SignInMethods["methods"]) => void; projectId: string; deploymentId: string; onSignedOut: () => void }) {
  const [methods, setMethods] = useState<SignInMethods | null>(null);
  const [clientId, setClientId] = useState("");
  const [clientSecret, setClientSecret] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const [invalid, setInvalid] = useState<GoogleField | undefined>();
  const [status, setStatus] = useState("");
  const pending = useLoadingHold(!methods && !error);

  const fail = useCallback((cause: unknown, saving?: GoogleField) => {
    if (signedOut(cause)) { onSignedOut(); return; }
    const refused = googleRefusal(cause, saving);
    setError(refused?.message ?? message(cause));
    setInvalid(refused?.field);
  }, [onSignedOut]);

  useEffect(() => {
    setMethods(null);
    return observeRequest(readSignInMethods(deploymentId), setMethods, fail);
  }, [deploymentId, fail]);

  const save = async (write: () => Promise<void>, onError: (cause: unknown) => void = fail) => {
    setSaving(true);
    setError("");
    setInvalid(undefined);
    setStatus("");
    try {
      await write();
    } catch (cause) {
      onError(cause);
    } finally {
      setSaving(false);
    }
  };

  const saveClient = () => {
    let field: GoogleField | undefined;
    return save(async () => {
      if (clientId.trim()) {
        field = "clientId";
        await setGoogleClientPart(projectId, GOOGLE_CLIENT_ID, clientId.trim());
        setClientId("");
      }
      if (clientSecret.trim()) {
        field = "clientSecret";
        await setGoogleClientPart(projectId, GOOGLE_CLIENT_SECRET, clientSecret.trim());
        setClientSecret("");
      }
      field = undefined;
      setMethods(await readSignInMethods(deploymentId));
      setStatus("Saved. Konae keeps the values and never shows them again.");
    }, (cause) => {
      fail(cause, field);
      if (field === "clientSecret") readSignInMethods(deploymentId).then(setMethods, () => {});
    });
  };

  const toggle = (next: boolean) => save(async () => {
    const saved = await saveSignInMethods(deploymentId, next);
    setMethods(saved);
    onSaved(saved.methods);
    setStatus(next ? "Google is on. The sign-in page shows Continue with Google now." : "Google is off. Other sign-in methods are unchanged.");
  });

  let body: ReactNode;
  if (!methods) body = pending ? <LoadingBlock label="Loading Google sign-in" rows={2} /> : null;
  else {
    const { clientIdSet, clientSecretSet } = methods.googleClient;
    const ready = clientIdSet && clientSecretSet;
    const on = methods.methods.includes("google");
    const setLabel = (set: boolean) => <Badge tone={set ? "success" : "neutral"}>{set ? "Set" : "Not set"}</Badge>;
    body = <>
      {methods.notice && on && !ready && <p className="access-mail" role="status"><TriangleAlert size={15} /><span>{methods.notice}</span></p>}
      <ol className="access-steps">
        <li>
          <strong>Make a Google client for this app.</strong>
          <p className="access-note">In the Google Cloud console, open APIs &amp; Services, then Credentials, and create an OAuth client ID of type Web application. Paste {methods.redirectUris.length > 1 ? "each address" : "this address"} under Authorized redirect URIs.</p>
          {methods.redirectUris.map((uri, index) => <CopyLine key={uri} label={redirectUriLabel(uri, index)} text={uri} />)}
        </li>
        <li>
          <strong>Paste the client ID and secret Google shows you.</strong>
          <div className="access-form-row">
            <Field label="Client ID" help={clientIdSet ? "Set. Paste a new one to replace it." : "Ends with .apps.googleusercontent.com"}>
              <Input value={clientId} aria-invalid={invalid === "clientId" || undefined} autoComplete="off" spellCheck={false} onChange={(event) => setClientId(event.target.value)} />
            </Field>
            <Field label="Client secret" help={clientSecretSet ? "Set. Paste a new one to replace it." : "Starts with GOCSPX- for a new client"}>
              <Input type="password" value={clientSecret} aria-invalid={invalid === "clientSecret" || undefined} autoComplete="off" onChange={(event) => setClientSecret(event.target.value)} />
            </Field>
          </div>
          <div className="access-actions">
            <span>Client ID {setLabel(clientIdSet)} Client secret {setLabel(clientSecretSet)}</span>
            <Button variant="primary" size="sm" loading={saving} disabled={!clientId.trim() && !clientSecret.trim()} onClick={() => void saveClient()}>Save client</Button>
          </div>
        </li>
        <li>
          <strong>Turn it on.</strong>
          <Switch checked={on} disabled={saving || (!ready && !on)} label="Continue with Google" onChange={(next) => void toggle(next)} />
          {!ready && !on && <p className="access-note access-disabled-reason">Set the client ID and the client secret first.</p>}
        </li>
      </ol>
      {error && <div className="access-error" role="alert">{error}</div>}
      {status && <div className="access-actions"><span role="status">{status}</span></div>}
      <p className="access-note">A person who continues with Google reaches the app account with the same email, whether it was made with a password or with Google. Google proves only Gmail addresses and addresses of a Google Workspace domain; anyone else signs in with email and password. The signup policy above still decides who may create an account.</p>
    </>;
  }

  return (
    <Card className="access-card" role="group" aria-label="Sign in with Google">
      <h3>Sign in with Google</h3>
      {body}
      {!methods && error && <div className="access-error" role="alert">{error}</div>}
    </Card>
  );
}

function InviteForm({ deploymentId, mailReady, mailReason, onInvited, onSignedOut, focusRequest = 0 }: { deploymentId: string; mailReady: boolean; mailReason: string; onInvited: () => void; onSignedOut: () => void; focusRequest?: number }) {
  const [text, setText] = useState("");
  const fieldRef = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    if (!focusRequest) return;
    let frame = requestAnimationFrame(() => {
      frame = requestAnimationFrame(() => {
        fieldRef.current?.scrollIntoView({ block: "center" });
        fieldRef.current?.focus({ preventScroll: true });
      });
    });
    return () => cancelAnimationFrame(frame);
  }, [focusRequest]);
  const [pending, setPending] = useState<PendingBatch | null>(null);
  const [error, setError] = useState("");
  const { busy: sending, run: sendInvitation } = useAccessAction(onSignedOut, setError);
  const [results, setResults] = useState<InvitationResult[]>([]);
  const reasonId = useId();
  const batch = parseEmailBatch(text);

  const invite = async () => {
    if (!mailReady || sending || batch.emails.length === 0 || batch.tooMany) return;
    const next = batchKey(pending, batch.emails);
    setPending(next);
    return sendInvitation(async () => {
      const answer = await createAppInvitations(deploymentId, [...batch.emails].sort(), next.key);
      setResults(answer.results);
      setPending(null);
      setText("");
      onInvited();
    });
  };

  const help = batch.tooMany
    ? `Invite at most ${MAX_INVITATION_BATCH} people at a time.`
    : "One address per line or separated by commas. Each person gets a link to create an app account; it works once and expires after seven days.";

  return (
    <Card className="access-card" role="group" aria-label="Invite people">
      <h3>Invite people</h3>
      <Field label="Email addresses" help={help}>
        <Textarea ref={fieldRef} rows={3} value={text} aria-invalid={batch.tooMany || undefined} placeholder="ana@example.com" onChange={(event) => setText(event.target.value)} />
      </Field>
      {error && <div className="access-error" role="alert">{error}{pending && " Sending the same addresses again is safe; nothing is sent twice."}</div>}
      <div className="access-actions">
        <Button variant="primary" size="sm" loading={sending} disabled={!mailReady || batch.emails.length === 0 || batch.tooMany} aria-describedby={mailReady ? undefined : reasonId} onClick={() => void invite()}>
          <Send size={13} /> {batch.emails.length > 1 ? `Invite ${batch.emails.length} people` : "Send invitation"}
        </Button>
        {!mailReady && <span id={reasonId} className="access-disabled-reason">Off: {mailReason}</span>}
      </div>
      {results.length > 0 && (
        <ul className="access-results" aria-label="Invitation results">
          {results.map((result) => {
            const view = invitationResultMessage(result);
            return <li key={result.email}><strong>{result.email}</strong><Badge tone={view.tone}>{view.label}</Badge><small>{view.text}</small></li>;
          })}
        </ul>
      )}
    </Card>
  );
}

function InvitationList({ deploymentId, mailReady, mailReason, changed, onChanged, onSignedOut }: { deploymentId: string; mailReady: boolean; mailReason: string; changed: number; onChanged: () => void; onSignedOut: () => void }) {
  const read = useCallback(() => listAppInvitations(deploymentId, { limit: PAGE }), [deploymentId]);
  const { list, setList, pending: invitationsPending, error, setError } = useAccessList(read, onSignedOut, changed);
  const rows = list?.invitations ?? null;
  const next = list?.nextCursor ?? null;
  const [loadingMore, setLoadingMore] = useState(false);
  const [resending, setResending] = useState<Record<string, string>>({});
  const [notice, setNotice] = useState("");
  const confirm = useConfirm(onSignedOut);
  const reasonId = useId();

  const more = async () => {
    if (!next) return;
    setLoadingMore(true);
    try {
      const page = await listAppInvitations(deploymentId, { limit: PAGE, cursor: next });
      setList((current) => ({ ...page, invitations: [...(current?.invitations ?? []), ...page.invitations] }));
    } catch (cause) {
      setError(message(cause));
    } finally {
      setLoadingMore(false);
    }
  };

  const resend = async (invitation: AppInvitation) => {
    if (!mailReady) return;
    const key = resending[invitation.invitationId] ?? `resend-${crypto.randomUUID()}`;
    setResending((current) => ({ ...current, [invitation.invitationId]: key }));
    setNotice("");
    try {
      await resendAppInvitation(deploymentId, invitation.invitationId, key);
      setNotice(`Sent a new link to ${invitation.email}. The earlier link no longer works.`);
      setResending(({ [invitation.invitationId]: _, ...rest }) => rest);
      onChanged();
    } catch (cause) {
      if (signedOut(cause)) onSignedOut();
      setNotice(`${invitation.email}: ${message(cause)}`);
      setResending(({ [invitation.invitationId]: _, ...rest }) => rest);
    }
  };

  let body: ReactNode;
  if (error && !rows) body = <div className="access-error" role="alert">{error}</div>;
  else if (!rows || invitationsPending) body = <LoadingBlock label="Loading invitations" />;
  else if (rows.length === 0) body = <p className="access-note">No invitations yet. Invite someone above and they appear here with their state.</p>;
  else body = (
    <div className="access-table-wrap">
      <table className="access-table">
        <thead><tr><th scope="col">Account</th><th scope="col">State</th><th scope="col">Email sent</th><th scope="col">Link</th><th scope="col"><span className="sr-only">Actions</span></th></tr></thead>
        <tbody>
          {rows.map((invitation) => {
            const view = invitationView(invitation);
            return (
              <tr key={invitation.invitationId}>
                <td className="access-email">{invitation.email}</td>
                <td><Badge tone={view.tone}>{view.label}</Badge></td>
                <td><Badge tone={view.delivery.tone}>{view.delivery.label}</Badge> <small>{view.sends}</small></td>
                <td><small>{expiryText(invitation)}</small></td>
                <td className="access-row-actions">
                  {view.canResend && <Button size="sm" disabled={!mailReady} loading={Boolean(resending[invitation.invitationId])} aria-describedby={mailReady ? undefined : reasonId} aria-label={`Resend invitation to ${invitation.email}`} onClick={() => void resend(invitation)}>Resend</Button>}
                  {view.canRevoke && <Button size="sm" variant="ghost" aria-label={`Revoke invitation to ${invitation.email}`} onClick={() => confirm.ask({
                    title: "Revoke this invitation?",
                    description: `The link sent to ${invitation.email} stops working. You can invite the address again later.`,
                    action: "Revoke invitation",
                    run: async () => { await revokeAppInvitation(deploymentId, invitation.invitationId); onChanged(); },
                  })}>Revoke</Button>}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );

  return (
    <Card className="access-card" role="group" aria-label="Invitations">
      <header className="access-card-head">
        <h3>Invitations</h3>
        <Button size="sm" variant="ghost" aria-label="Refresh invitations" onClick={onChanged}><RefreshCw size={13} /></Button>
      </header>
      {!mailReady && rows && rows.length > 0 && <span id={reasonId} className="sr-only">Resend is off: {mailReason}</span>}
      {body}
      {error && rows && <div className="access-error" role="alert">{error}</div>}
      <p className="access-note" role="status">{notice}</p>
      {next && <Button size="sm" loading={loadingMore} onClick={() => void more()}>Show more invitations</Button>}
      {confirm.dialog}
    </Card>
  );
}

const stateFilters: Array<{ value: "" | AppUserState; label: string }> = [
  { value: "", label: "All app accounts" },
  { value: "active", label: "Active" },
  { value: "pending", label: "Pending" }, { value: "suspended", label: "Suspended" }];

function sqlId(id: string) {
  return `'${id.replaceAll("'", "''")}'`;
}

function accountNotice(user: AppUser, host?: string) {
  if (user.state === "suspended") return "";
  if (user.email && user.state === "active" && !user.verified) return "Email not verified";
  if (user.passkeys?.length) {
    if (host && !user.passkeys.some((key) => key.rp === host)) {
      return user.email ? "Add a passkey for this address" : "Reset needed for this address";
    }
    return "";
  }
  if (user.email) return "";
  if (user.enrollmentExpiresAt) return "Waiting for passkey";
  return user.state === "active" ? "Reset needed" : "No active link";
}

function AccountList({ manage, deploymentId, changed, onSignedOut, personal, passkeyHost, isFormTemplate }: { manage: (user: AppUser | "create") => void; personal: boolean; passkeyHost?: string; isFormTemplate?: boolean; deploymentId: string; changed: number; onSignedOut: () => void }) {
  const [filter, setFilter] = useState<"" | AppUserState>("");
  const [cursors, setCursors] = useState<Array<string | undefined>>([undefined]);
  const cursor = cursors[cursors.length - 1];
  const read = useCallback(async () => {
    const page = await listAppUsers(deploymentId, {
      limit: PAGE, ...(cursor ? { cursor } : {}), ...(filter ? { state: filter } : {}),
    });
    const readers = new Set<string>();
    let inboxError = "";
    if (isFormTemplate && page.users.length) {
      const ids = page.users.map(({ userId }) => sqlId(userId)).join(",");
      try {
        const db = new HostedDatabaseClient(deploymentId);
        const result = await db.runSql(`SELECT user_id FROM admins WHERE user_id IN (${ids}) LIMIT ${PAGE}`);
        for (const row of result.rows) readers.add(String(row.user_id));
      } catch (cause) {
        if (signedOut(cause)) throw cause;
        inboxError = "Could not check who can read the inbox. " + message(cause);
      }
    }
    return { ...page, readers, inboxError };
  }, [deploymentId, cursor, filter, isFormTemplate]);
  const [accountVersion, setAccountVersion] = useState(0);
  const { list, pending: accountsPending, error, setError, reload } = useAccessList(read, onSignedOut, changed + accountVersion);
  const [selectedId, setSelectedId] = useState("");
  const [inbox, setInbox] = useState("");
  const rows = list?.users ?? null;
  const refreshAccounts = useCallback(() => setAccountVersion((n) => n + 1), []);
  const selected = rows?.find((user) => user.userId === selectedId);
  const updateInbox = (user: AppUser, give: boolean) => confirm.ask({
    title: give ? "Give this person access to the inbox?" : "Remove this person's inbox access?",
    description: `${user.name} · ${user.userId} ${give ? "will be able to read all messages sent through this form." : "will lose access to the inbox. Their account and the messages will stay."}`,
    action: give ? "Give inbox access" : "Remove inbox access",
    run: async () => {
      setInbox("");
      if (give) {
        const current = await listAppUsers(deploymentId, { userId: user.userId });
        if (!current.users.some((u) => u.userId === user.userId && u.state === "active")) throw new Error("Choose an active account.");
      }
      const db = new HostedDatabaseClient(deploymentId);
      const id = sqlId(user.userId);
      await db.runSql(give ? `INSERT OR IGNORE INTO admins (user_id) VALUES (${id})` : `DELETE FROM admins WHERE user_id = ${id}`);
      const result = await db.runSql(`SELECT user_id FROM admins WHERE user_id = ${id} LIMIT 1`);
      reload();
      if ((result.rows[0]?.user_id === user.userId) !== give) throw new Error("Could not confirm inbox access.");
      setInbox(`Inbox access ${give ? "confirmed" : "removed"} for ${user.name} · ${user.userId}.`);
    },
  });
  const next = list?.nextCursor ?? null;
  const confirm = useConfirm(onSignedOut);

  const resume = async (user: AppUser) => {
    try {
      await resumeAppUser(deploymentId, user.userId);
      reload();
    } catch (cause) {
      if (signedOut(cause)) onSignedOut();
      setError(message(cause));
    }
  };

  const enter = async (user: AppUser) => {
    const tab = window.open("", "_blank");
    try {
      const { url } = await enterAsAppUser(deploymentId, user.userId);
      if (tab) { tab.opener = null; tab.location.replace(url); }
      else window.location.assign(url);
    } catch (cause) {
      tab?.close();
      if (signedOut(cause)) onSignedOut();
      setError(message(cause));
    }
  };

  return (
    <Card className="access-card" role="group" aria-label="App accounts">
      <header className="access-card-head">
        <h3>App accounts</h3>
        {!personal && <Button onClick={() => manage("create")}>Create user</Button>}
        <Select aria-label="Show app accounts" value={filter} onChange={(event) => { setFilter(event.target.value as "" | AppUserState); setCursors([undefined]); }}>
          {stateFilters.map((option) => <option key={option.value} value={option.value}>{option.label}</option>)}
        </Select>
      </header>
      <p className="access-note">Use the ID below each name to distinguish accounts.{!personal && " Open as starts an audited support session. It cannot register a passkey."}</p>
      {isFormTemplate && <p className="access-note">Choose an active account to read the form inbox. Receiving email notifications does not grant access.</p>}
      {isFormTemplate && list?.inboxError && <p role="alert">{list.inboxError} <Button size="sm" onClick={reload}>Retry</Button></p>}
      {inbox && <p role="status">{inbox}</p>}
      {error && <div className="access-error" role="alert">{error}</div>}
      {!rows || accountsPending ? <LoadingBlock label="Loading app accounts" rows={4} /> : rows.length === 0 ? (
        <p className="access-note">{filter ? `No ${userStateView[filter].label.toLowerCase()} app accounts.` : "No app accounts yet. People appear here once they sign up or you invite them."}</p>
      ) : (
        <div className="access-table-wrap">
          <table className="access-table">
            <thead><tr><th scope="col">Account</th><th scope="col">State</th><th scope="col">Since</th><th scope="col"><span className="sr-only">Actions</span></th></tr></thead>
            <tbody>
              {rows.map((user) => (
                <tr key={user.userId}>
                  <td className="access-email">{user.name ?? user.email}<small className="access-user-id" title="The account ID an action binds as actor.id">{user.userId}</small></td>
                  <td>
                    <Badge tone={userStateView[user.state].tone} title={personal && user.state === "pending" ? "This person has not registered a passkey yet." : userStateView[user.state].sentence}>
                      {userStateView[user.state].label}
                    </Badge>{" "}
                    <small>{accountNotice(user, passkeyHost)}</small>
                  </td>
                  <td><small>{formatDate(user.createdAt)}</small></td>
                  <td className="access-row-actions">
                    {isFormTemplate && list && !list.inboxError && (list.readers.has(user.userId)
                      ? <Button size="sm" onClick={() => updateInbox(user, false)}>Remove inbox access</Button>
                      : user.state === "active" && <Button size="sm" onClick={() => updateInbox(user, true)}>Give inbox access</Button>)}
                    {user.email ? <Button size="sm" aria-label={`Manage passkeys for ${user.email}`} onClick={() => manage(user)}>Passkeys</Button> : <Button size="sm" onClick={() => setSelectedId(selectedId === user.userId ? "" : user.userId)}>Passkeys</Button>}
                    {user.email && user.state === "active" && <Button size="sm" variant="ghost" aria-label={`Open the app as ${user.email}`} onClick={() => void enter(user)}>Open as</Button>}
                    {user.state === "suspended"
                      ? <Button size="sm" aria-label={`Resume ${user.name ?? user.email}`} onClick={() => void resume(user)}>Resume</Button>
                      : <Button size="sm" variant="ghost" aria-label={`Suspend ${user.name ?? user.email}`} onClick={() => confirm.ask({
                        title: "Suspend this app account?",
                        description: `${user.name ?? user.email} · ${user.userId} will be signed out and cannot sign in until you resume the account. Their data and roles stay.`,
                        action: "Suspend app account",
                        run: async () => { await suspendAppUser(deploymentId, user.userId); reload(); },
                      })}>Suspend</Button>}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {(cursors.length > 1 || next) && (
        <nav className="access-actions" aria-label="App account pages">
          <Button size="sm" disabled={cursors.length === 1} onClick={() => setCursors((current) => current.slice(0, -1))}>Previous</Button>
          <span>Page {cursors.length}</span>
          <Button size="sm" disabled={!next} onClick={() => next && setCursors((current) => [...current, next])}>Next</Button>
        </nav>
      )}
      {selected && <PersonalEnrollment key={selected.userId} deploymentId={deploymentId} account={selected} onSignedOut={onSignedOut} onChanged={refreshAccounts} />}
      {confirm.dialog}
    </Card>
  );
}
