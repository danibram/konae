import { AccountPasskeyDialog } from "./AccountPasskeyDialog";
import { MailWarning, RefreshCw, Send, Users } from "lucide-react";
import { useCallback, useEffect, useId, useRef, useState, type ReactNode } from "react";
import {
  HostedDatabaseClient, createAppInvitations, listAppInvitations, listAppUsers, readMailStatus, resendAppInvitation, resumeAppUser,
  revokeAppInvitation, enterAsAppUser, suspendAppUser,
  type AppInvitation, type AppUser, type AppUserState, type InvitationResult, type MailStatus,
} from "../deployments/client";
import {
  batchKey, canResetPasskeys, expiryText, formatDate, invitationResultMessage, invitationView, mailReadiness, parseEmailBatch, signInFacts,
  userStateView, MAX_INVITATION_BATCH, type PendingBatch } from "./app-access";
import { Badge, Button, Card, EmptyState, Field, LoadingBlock, Outcome, Select, Textarea } from "./ui";
import { CopyLine } from "./IntegrationsView";
import { useTextDraft } from "./settings-drafts";
import { useAccessList } from "./use-access-list";
import { message, observeRequest, signedOut, useAccessAction } from "./access-requests";
import { CopyButton } from "./CopyButton";
import { useConfirm } from "./useConfirm";
import { PersonalEnrollment } from "./PersonalEnrollment";
import type { PublishedModules } from "./use-published-modules";
import "./app-access.css";

type Props = {
  projectId: string;
  deploymentId?: string;
  deploymentUrl?: string;
  appName: string;
  ownerEmail?: string;
  isFormTemplate: boolean;
  inviteFocus: number;
  modules: PublishedModules;
  onSignedOut: () => void;
  onOpenSignIn: () => void;
  onDeploy: () => void;
};

const PAGE = 25;

export function AppUsersView({ projectId, appName, ownerEmail, deploymentUrl, isFormTemplate, deploymentId, modules, onSignedOut, onOpenSignIn, onDeploy, inviteFocus }: Props) {
  const [dialog, setDialog] = useState<AppUser | "create">();
  const [mail, setMail] = useState<MailStatus | null>(null);
  const [mailError, setMailError] = useState("");
  const [changed, setChanged] = useState(0);
  const onChanged = useCallback(() => setChanged((value) => value + 1), []);
  const auth = modules.view?.modules.auth;
  const { methods, policy, personal, passkeyOrigin } = signInFacts(auth);
  const accountsOn = auth?.state.on === true;

  useEffect(() => {
    if (!deploymentId || !accountsOn) return;
    return observeRequest(readMailStatus(), setMail, (cause) => {
      if (signedOut(cause)) onSignedOut();
      setMailError(message(cause));
    });
  }, [deploymentId, accountsOn, onSignedOut]);

  if (!deploymentId) return <EmptyState className="settings-empty" icon={<Users size={24} />} title="No app accounts yet" description="People can have accounts once the app is published. Deploy it, then invite people and manage their accounts here." action={<Button variant="primary" onClick={onDeploy}>Deploy</Button>} />;
  if (!auth) return modules.error
    ? <div className="settings-error" role="alert">{modules.error} <Button size="sm" onClick={modules.reload}>Try again</Button></div>
    : <LoadingBlock label="Reading accounts" rows={3} />;
  if (!accountsOn) return <EmptyState className="settings-empty" icon={<Users size={24} />} title="App accounts are off" description="Turn them on before you invite people." action={<Button variant="primary" onClick={onOpenSignIn}>Open Sign-in</Button>} />;

  const readiness = mailError ? { ready: false, reason: `Could not read the mail status: ${mailError}` } : mailReadiness(mail);
  return (
    <section className="access-view" aria-label="App users">
      <p className="settings-note">People you invite can use {appName}. They get no access to this editor.{ownerEmail && <> You manage it as {ownerEmail}.</>}{deploymentUrl && <> <a href={deploymentUrl} target="_blank" rel="noreferrer">Open the app</a></>}</p>
      {personal ? <Card className="access-card">
        <h3>Invite without email</h3>
        <p className="access-note">{policy?.passkeys ? "Anyone can also create an account from the app's sign-in page." : "Only people you invite can join."} Each person creates their own passkey on the app's site.</p>
        <PersonalEnrollment key={deploymentId} deploymentId={deploymentId} onChanged={onChanged} onSignedOut={onSignedOut} />
      </Card> : null}
      {!readiness.ready && <p className="access-mail" role="status"><MailWarning size={15} /><span>{readiness.reason}</span></p>}
      <InviteForm projectId={projectId} deploymentId={deploymentId} mailReady={readiness.ready} mailReason={readiness.reason} onInvited={onChanged} onSignedOut={onSignedOut} focusRequest={inviteFocus} onCreateUser={personal ? undefined : () => setDialog("create")} />
      <InvitationList deploymentId={deploymentId} localMailbox={mail?.transport === "development"} mailReady={readiness.ready} mailReason={readiness.reason} changed={changed} onChanged={onChanged} onSignedOut={onSignedOut} />
      {dialog && <AccountPasskeyDialog deploymentId={deploymentId} signIn={{ methods }} mailReady={readiness.ready}
        user={dialog === "create" ? undefined : dialog} onClose={() => setDialog(undefined)}
        onChanged={() => { onChanged(); modules.reload(); }} />}
      <AccountList manage={setDialog} key={deploymentId} deploymentId={deploymentId} changed={changed} onSignedOut={onSignedOut} personal={personal} passkeyHost={passkeyOrigin ? new URL(passkeyOrigin).hostname : undefined} isFormTemplate={isFormTemplate} />
    </section>
  );
}

function InviteForm({ projectId, deploymentId, mailReady, mailReason, onInvited, onSignedOut, onCreateUser, focusRequest = 0 }: { onCreateUser?: () => void; projectId: string; deploymentId: string; mailReady: boolean; mailReason: string; onInvited: () => void; onSignedOut: () => void; focusRequest?: number }) {
  const [text, setText] = useTextDraft(projectId, "users", "invite");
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
    <Card className="access-card" role="group" aria-label={onCreateUser ? "Invite people" : "Invite by email"}>
      <h3>{onCreateUser ? "Invite people" : "Invite by email"}</h3>
      <Field label="Email addresses" help={help}>
        <Textarea ref={fieldRef} rows={3} value={text} aria-invalid={batch.tooMany || undefined} placeholder="ana@example.com" onChange={(event) => setText(event.target.value)} />
      </Field>
      {error && <div className="access-error" role="alert">{error}{pending && " Sending the same addresses again is safe; nothing is sent twice."}</div>}
      <div className="access-actions">
        <Button variant="primary" size="sm" loading={sending} disabled={!mailReady || batch.emails.length === 0 || batch.tooMany} aria-describedby={mailReady ? undefined : reasonId} onClick={() => void invite()}>
          <Send size={13} /> {batch.emails.length > 1 ? `Invite ${batch.emails.length} people` : "Send invitation"}
        </Button>
        {!mailReady && <span id={reasonId} className="access-disabled-reason">Off: {mailReason}</span>}
        {onCreateUser && <button type="button" className="link-button" onClick={onCreateUser}>Invite somebody without email</button>}
      </div>
      <div role="status">{results.length > 0 && (
        <ul className="access-results" aria-label="Invitation results">
          {results.map((result) => {
            const view = invitationResultMessage(result);
            return <li key={result.email}><strong>{result.email}</strong><Badge tone={view.tone}>{view.label}</Badge><small>{view.text}</small>
              {result.status === "invited" && result.acceptUrl && <div className="access-invite-link"><code>{result.acceptUrl}</code><CopyButton label={`Copy the invitation link for ${result.email}`} value={result.acceptUrl} /></div>}</li>;
          })}
        </ul>
      )}</div>
    </Card>
  );
}

function InvitationList({ deploymentId, localMailbox, mailReady, mailReason, changed, onChanged, onSignedOut }: { deploymentId: string; localMailbox: boolean; mailReady: boolean; mailReason: string; changed: number; onChanged: () => void; onSignedOut: () => void }) {
  const read = useCallback(() => listAppInvitations(deploymentId, { limit: PAGE }), [deploymentId]);
  const { list, setList, pending: invitationsPending, error, setError } = useAccessList(read, onSignedOut, changed);
  const rows = list?.invitations ?? null;
  const next = list?.nextCursor ?? null;
  const [loadingMore, setLoadingMore] = useState(false);
  const [resending, setResending] = useState<Record<string, string>>({});
  const [notice, setNotice] = useState("");
  const [newLink, setNewLink] = useState("");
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
    setNewLink("");
    confirm.clear();
    try {
      const { acceptUrl, delivery } = await resendAppInvitation(deploymentId, invitation.invitationId, key);
      setNotice(acceptUrl
        ? `No email left the server. Send this new link to ${invitation.email} yourself. The earlier link no longer works.`
        : delivery === "queued" ? `Sent a new link to ${invitation.email}. The earlier link no longer works.`
          : `The email to ${invitation.email} did not leave, and the earlier link no longer works. Wait a minute and resend it.`);
      setNewLink(acceptUrl ?? "");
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
                <td><Badge tone={view.delivery.tone}>{localMailbox && invitation.delivery === "queued" ? "In the mailbox file" : view.delivery.label}</Badge> <small>{view.sends}</small></td>
                <td><small>{expiryText(invitation)}</small></td>
                <td className="access-row-actions">
                  {view.canResend && <Button size="sm" disabled={!mailReady} loading={Boolean(resending[invitation.invitationId])} aria-describedby={mailReady ? undefined : reasonId} aria-label={`Resend invitation to ${invitation.email}`} onClick={() => void resend(invitation)}>Resend</Button>}
                  {view.canRevoke && <Button size="sm" variant="ghost" aria-label={`Revoke invitation to ${invitation.email}`} onClick={() => confirm.ask({
                    title: "Revoke this invitation?",
                    description: `The link sent to ${invitation.email} stops working. You can invite the address again later.`,
                    action: "Revoke invitation", done: `Revoked the invitation to ${invitation.email}.`,
                    run: async () => { setNotice(""); setNewLink(""); await revokeAppInvitation(deploymentId, invitation.invitationId); onChanged(); },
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
      <Outcome text={notice} />
      {newLink && <CopyLine label="Invitation link" text={newLink} />}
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

function accountNotice(user: AppUser, passkeysOnly: boolean, host?: string) {
  if (user.state === "suspended") return "";
  if (user.email && user.state === "active" && !user.verified) return "Email not verified";
  if (user.passkeys?.length) {
    if (host && !user.passkeys.some((key) => key.rp === host)) {
      return canResetPasskeys(user, passkeysOnly) ? "Reset needed for this address" : "Add a passkey for this address";
    }
    return "";
  }
  if (!canResetPasskeys(user, passkeysOnly)) return "";
  if (user.enrollmentExpiresAt) return "Waiting for passkey";
  return user.state === "active" || user.credentials?.length ? "Reset needed" : "No active link";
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
  const refreshAccounts = useCallback(() => { setInbox(""); setAccountVersion((n) => n + 1); }, []);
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
    setInbox("");
    confirm.clear();
    try {
      const { state } = await resumeAppUser(deploymentId, user.userId);
      setInbox(state === "active" ? `${user.name ?? user.email} can sign in again.` : `${user.name ?? user.email} is no longer suspended. ${user.email ? "They still have to accept an invitation, so send a new one." : `They still need a passkey. Choose Passkeys beside the account and ${user.credentials?.length ? "reset the lost passkeys" : "replace the enrollment link"}.`}`);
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
      {rows && rows.length > 0 && <p className="access-note">Two people can share a name, so each account shows its ID.{!personal && " Open as signs you in as that person, and Konae writes it to the installation's audit log."}</p>}
      {isFormTemplate && <p className="access-note">Choose an active account to read the form inbox. Receiving email notifications does not grant access.</p>}
      {isFormTemplate && list?.inboxError && <p role="alert">{list.inboxError} <Button size="sm" onClick={reload}>Retry</Button></p>}
      <Outcome text={inbox} />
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
                    <Badge tone={userStateView[user.state].tone} title={personal && user.state === "pending" ? "This person needs to register a passkey to sign in." : userStateView[user.state].sentence}>
                      {userStateView[user.state].label}
                    </Badge>{" "}
                    <small>{accountNotice(user, personal, passkeyHost)}</small>
                  </td>
                  <td className="access-date"><small>{formatDate(user.createdAt)}</small></td>
                  <td className="access-row-actions">
                    {isFormTemplate && list && !list.inboxError && (list.readers.has(user.userId)
                      ? <Button size="sm" onClick={() => updateInbox(user, false)}>Remove inbox access</Button>
                      : user.state === "active" && <Button size="sm" onClick={() => updateInbox(user, true)}>Give inbox access</Button>)}
                    {user.email ? <Button size="sm" aria-label={`Manage passkeys for ${user.email}`} onClick={() => manage(user)}>Passkeys</Button> : <Button size="sm" onClick={() => setSelectedId(selectedId === user.userId ? "" : user.userId)}>Passkeys</Button>}
                    {!personal && user.email && user.state === "active" && <Button size="sm" variant="ghost" aria-label={`Open the app as ${user.email}`} onClick={() => void enter(user)}>Open as</Button>}
                    {user.state === "suspended"
                      ? <Button size="sm" aria-label={`Resume ${user.name ?? user.email}`} onClick={() => void resume(user)}>Resume</Button>
                      : <Button size="sm" variant="ghost" aria-label={`Suspend ${user.name ?? user.email}`} onClick={() => confirm.ask({
                        title: "Suspend this app account?",
                        description: `${user.name ?? user.email} · ${user.userId} will be signed out and cannot sign in until you resume the account. Their data and roles stay.`,
                        action: "Suspend app account", done: `${user.name ?? user.email} is suspended.`,
                        run: async () => { setInbox(""); await suspendAppUser(deploymentId, user.userId); reload(); },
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
