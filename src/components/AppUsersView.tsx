import { AccountPasskeyDialog } from "./AccountPasskeyDialog";
import { MailWarning, RefreshCw, Send } from "lucide-react";
import { useCallback, useEffect, useId, useRef, useState, type ComponentProps, type ReactNode } from "react";
import {
  HostedDatabaseClient, createAppInvitations, listAppInvitations, listAppUsers, readMailStatus, resendAppInvitation, resumeAppUser,
  revokeAppInvitation, enterAsAppUser, suspendAppUser, verifyAppUser, sendAppUserVerification,
  type AppInvitation, type AppUser, type AppUserPage, type AppUserState, type InvitationResult, type MailStatus,
} from "../deployments/client";
import {
  batchKey, canResetPasskeys, expiryText, formatDate, invitationResultMessage, invitationView, mailReadiness, parseEmailBatch, signInFacts,
  userStateView, MAX_INVITATION_BATCH, type PendingBatch } from "./app-access";
import { Badge, Button, Card, Field, LoadingBlock, Outcome, Select, Textarea } from "./ui";
import { CopyLine } from "./IntegrationsView";
import { useTextDraft } from "./settings-drafts";
import { useAccessList } from "./use-access-list";
import { message, observeRequest, signedOut, useAccessAction } from "./access-requests";
import { CopyButton } from "./CopyButton";
import { useConfirm } from "./useConfirm";
import { SignInSettings } from "./SignInSettings";
import { PersonalEnrollment } from "./PersonalEnrollment";
import type { PublishedModules } from "./use-published-modules";
import "./app-access.css";

type AccountProps = {
  projectId: string;
  deploymentId: string;
  deploymentUrl?: string;
  appName: string;
  ownerEmail?: string;
  isFormTemplate: boolean;
  inviteFocus: number;
  modules: PublishedModules;
  onSignedOut: () => void;
  onOpenSignIn: () => void;
  onOccupancy: (occupied: boolean) => void;
  shown: boolean;
};

const PAGE = 25;

type Props = Omit<ComponentProps<typeof SignInSettings>, "occupied"> &
  Pick<AccountProps, "appName" | "ownerEmail" | "isFormTemplate" | "inviteFocus" | "onSignedOut" | "shown">;

export function AppUsersView({ appName, ownerEmail, isFormTemplate, inviteFocus, onSignedOut, shown, ...settings }: Props) {
  const signInRef = useRef<HTMLDivElement>(null);
  const [occupied, setOccupied] = useState<boolean>();
  const { projectId, deploymentId, modules, url } = settings;
  return <section className="access-view" aria-label="App users">
    {deploymentId && modules.view?.modules.auth?.state.on === true &&
      <AppAccounts projectId={projectId} deploymentId={deploymentId} deploymentUrl={url} appName={appName}
        ownerEmail={ownerEmail} isFormTemplate={isFormTemplate} inviteFocus={inviteFocus} modules={modules}
        onSignedOut={onSignedOut} shown={shown} onOccupancy={setOccupied}
        onOpenSignIn={() => { signInRef.current?.focus(); signInRef.current?.scrollIntoView({ block: "start" }); }} />}
    <div ref={signInRef} tabIndex={-1}>
      <SignInSettings {...settings} occupied={occupied} />
    </div>
  </section>;
}

function AppAccounts({ projectId, appName, ownerEmail, deploymentUrl, isFormTemplate, deploymentId, modules, onSignedOut, onOpenSignIn, inviteFocus, onOccupancy, shown }: AccountProps) {
  const [dialog, setDialog] = useState<AppUser | "create">();
  const [mail, setMail] = useState<MailStatus | null>(null);
  const [mailError, setMailError] = useState("");
  const [changed, setChanged] = useState(0);
  const onChanged = useCallback(() => setChanged((value) => value + 1), []);
  const wasShown = useRef(shown);
  useEffect(() => {
    if (shown && !wasShown.current) onChanged();
    wasShown.current = shown;
    if (!shown) return;
    const refresh = () => { if (!document.hidden) onChanged(); };
    document.addEventListener("visibilitychange", refresh);
    return () => document.removeEventListener("visibilitychange", refresh);
  }, [shown, onChanged]);
  const auth = modules.view?.modules.auth;
  const { methods, policy, personal, passkeyOrigin } = signInFacts(auth);

  useEffect(() => {
    return observeRequest(readMailStatus(), setMail, (cause) => {
      if (signedOut(cause)) onSignedOut();
      setMailError(message(cause));
    });
  }, [onSignedOut]);

  const readiness = mailError ? { ready: false, reason: `Could not read the mail status: ${mailError}` } : mailReadiness(mail);
  return (
    <>
      <p className="settings-note">People you invite can use {appName}. They get no access to this editor.{ownerEmail && <> You manage it as {ownerEmail}.</>}{deploymentUrl && <> <a href={deploymentUrl} target="_blank" rel="noreferrer">Open the app</a></>}{" "}<button className="link-button" type="button" onClick={onOpenSignIn}>Signup and sign-in</button></p>
      <AccountList onOccupancy={onOccupancy} manage={setDialog} onChanged={onChanged} mailReady={readiness.ready} localMailbox={mail?.transport === "development"} key={deploymentId} deploymentId={deploymentId} changed={changed} onSignedOut={onSignedOut} personal={personal} passkeyHost={passkeyOrigin ? new URL(passkeyOrigin).hostname : undefined} isFormTemplate={isFormTemplate} />
      <Invitations projectId={projectId} deploymentId={deploymentId} localMailbox={mail?.transport === "development"}
        mailReady={readiness.ready} mailReason={readiness.reason} changed={changed} onChanged={onChanged}
        onSignedOut={onSignedOut} focusRequest={inviteFocus}>
        {personal && <>
          <strong>Invite without email</strong>
          <p className="access-note">{policy?.passkeys ? "Anyone can also create an account from the app's sign-in page." : "Only people you invite can join."} Each person creates their own passkey on the app's site.</p>
          <PersonalEnrollment key={deploymentId} deploymentId={deploymentId} onChanged={onChanged} onSignedOut={onSignedOut} />
        </>}
      </Invitations>
      {dialog && <AccountPasskeyDialog deploymentId={deploymentId} signIn={{ methods }} mailReady={readiness.ready}
        user={dialog === "create" ? undefined : dialog} onClose={() => setDialog(undefined)}
        onChanged={() => { onChanged(); modules.reload(); }} />}
    </>
  );
}

function InviteForm({ projectId, deploymentId, mailReady, reasonId, onInvited, onSignedOut, focusRequest = 0 }: { projectId: string; deploymentId: string; mailReady: boolean; reasonId: string; onInvited: (results: InvitationResult[]) => void; onSignedOut: () => void; focusRequest?: number }) {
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
  const batch = parseEmailBatch(text);

  const invite = async () => {
    if (!mailReady || sending || batch.emails.length === 0 || batch.tooMany) return;
    const next = batchKey(pending, batch.emails);
    setPending(next);
    return sendInvitation(async () => {
      const answer = await createAppInvitations(deploymentId, [...batch.emails].sort(), next.key);
      setPending(null);
      setText("");
      onInvited(answer.results);
    });
  };

  const help = batch.tooMany
    ? `Invite at most ${MAX_INVITATION_BATCH} people at a time.`
    : "Separate addresses with commas or line breaks. Each person gets a single-use link that expires after seven days.";

  return (
    <>
      <Field label="Email addresses" help={help}>
        <Textarea ref={fieldRef} rows={3} value={text} aria-invalid={batch.tooMany || undefined} placeholder="ana@example.com" onChange={(event) => setText(event.target.value)} />
      </Field>
      {error && <div className="access-error" role="alert">{error}{pending && " Sending the same addresses again is safe; nothing is sent twice."}</div>}
      <div className="access-actions">
        <Button variant="primary" size="sm" loading={sending} disabled={!mailReady || batch.emails.length === 0 || batch.tooMany} aria-describedby={mailReady ? undefined : reasonId} onClick={() => void invite()}>
          <Send size={13} /> {batch.emails.length > 1 ? `Invite ${batch.emails.length} people` : "Send invitation"}
        </Button>
      </div>
    </>
  );
}

function Invitations({ children, projectId, localMailbox, focusRequest, deploymentId, mailReady, mailReason, changed, onChanged, onSignedOut }: { children: ReactNode; projectId: string; localMailbox: boolean; deploymentId: string; mailReady: boolean; mailReason: string; focusRequest: number; changed: number; onChanged: () => void; onSignedOut: () => void }) {
  const read = useCallback(() => listAppInvitations(deploymentId, { limit: PAGE }), [deploymentId]);
  const [results, setResults] = useState<InvitationResult[]>([]);
  const [inviteLink, setInviteLink] = useState<{ invitationId: string; sends: number; url: string; email: string }>();
  const reconcile = useCallback(({ invitations }: { invitations: AppInvitation[] }) => {
    const current = (id: string, sends?: number) => {
      const row = invitations.find((item) => item.invitationId === id);
      return !row || (row.status === "pending" && (sends === undefined || row.sends === sends));
    };
    setResults((batch) => batch.filter((result) =>
      !("invitationId" in result) || current(result.invitationId, result.status === "invited" ? 1 : undefined)));
    setInviteLink((link) => link && current(link.invitationId, link.sends) ? link : undefined);
  }, []);
  const { list, setList, pending: invitationsPending, error, setError } = useAccessList(read, onSignedOut, changed, reconcile);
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
      reconcile(page);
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
    confirm.clear();
    try {
      setInviteLink(undefined);
      const result = await resendAppInvitation(deploymentId, invitation.invitationId, key);
      let page = await listAppInvitations(deploymentId, { limit: PAGE });
      let current = page.invitations.find((item) => item.invitationId === invitation.invitationId);
      while (!current && page.nextCursor) {
        page = await listAppInvitations(deploymentId, { limit: PAGE, cursor: page.nextCursor });
        current = page.invitations.find((item) => item.invitationId === invitation.invitationId);
      }
      if (!current || current.status !== "pending" || current.sends <= invitation.sends || current.expiresAt !== result.expiresAt) {
        throw new Error("This invitation changed. Refresh the list to check it.");
      }
      reconcile({ invitations: [current] });
      if (result.delivery === "local-mailbox" && result.acceptUrl) {
        setInviteLink({ invitationId: current.invitationId, sends: current.sends, url: result.acceptUrl, email: current.email });
      } else {
        setNotice(result.delivery === "queued" ? `Queued a new invitation for ${invitation.email}.` : `Could not send the invitation to ${invitation.email}.`);
      }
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
                    run: async () => { setNotice(""); setInviteLink(undefined); await revokeAppInvitation(deploymentId, invitation.invitationId); onChanged(); },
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
      {children}
      {!mailReady && <p id={reasonId} className="access-mail" role="status"><MailWarning size={15} /><span>{mailReason}</span></p>}
      <InviteForm projectId={projectId} deploymentId={deploymentId} mailReady={mailReady} reasonId={reasonId} onInvited={(batch) => {
        setResults(batch);
        setInviteLink(undefined);
        setNotice("");
        onChanged();
      }} onSignedOut={onSignedOut} focusRequest={focusRequest} />
      <div role="status">{results.length > 0 && (
        <ul className="access-results" aria-label="Invitation results">
          {results.map((result) => {
            const view = invitationResultMessage(result);
            return <li key={result.email}><strong>{result.email}</strong><Badge tone={view.tone}>{view.label}</Badge><small>{view.text}</small>
              {result.status === "invited" && result.acceptUrl && <div className="access-invite-link"><code>{result.acceptUrl}</code><CopyButton label={`Copy the invitation link for ${result.email}`} value={result.acceptUrl} /></div>}</li>;
          })}
        </ul>
      )}</div>
      {body}
      {error && rows && <div className="access-error" role="alert">{error}</div>}
      <Outcome text={notice} />
      {inviteLink && <>
        <p className="access-note" role="status">No email left this server. Share this link only with {inviteLink.email}.</p>
        <CopyLine key={inviteLink.url} label="Invitation link" text={inviteLink.url} />
      </>}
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
  if (user.pendingInvitationId) return "Invitation pending";
  if (user.ownerVerifiedAt && !user.emailVerified) {
    return user.needsPassword ? "Verified by owner · Needs a password" : "Verified by owner";
  }
  if (user.email && !user.verified) return "Email not verified";
  if (user.emailVerified && !user.passkeys?.length && !passkeysOnly) return "Email verified";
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

function AccountList({ onOccupancy, mailReady, localMailbox, onChanged, manage, deploymentId, changed, onSignedOut, personal, passkeyHost, isFormTemplate }: { onOccupancy: AccountProps["onOccupancy"]; mailReady: boolean; localMailbox: boolean; onChanged: () => void; manage: (user: AppUser | "create") => void; personal: boolean; passkeyHost?: string; isFormTemplate?: boolean; deploymentId: string; changed: number; onSignedOut: () => void }) {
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
  const onRead = useCallback(({ users }: AppUserPage) => {
    if (users.length || (!filter && !cursor)) onOccupancy(users.length > 0);
  }, [filter, cursor, onOccupancy]);
  const { list, pending: accountsPending, error, setError, reload } = useAccessList(read, onSignedOut, changed + accountVersion, onRead);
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

  const [verification, setVerification] = useState<{ text: string; url?: string; label?: string }>();
  const verifyAsOwner = (user: AppUser) => {
    const { email, needsPassword } = user;
    if (!email) return;
    const effect = needsPassword
      ? "The old password link will stop working."
      : user.state === "pending"
        ? "This activates the account and cancels earlier links. You will get a private link for this person to choose a password."
        : "The current password will keep working. Only verify this account if you know who controls it.";
    confirm.ask({
      title: needsPassword ? "Replace the password link?" : "Verify this user now?",
      description: `${email} · ${user.userId}. ${effect} Konae will not send email.`,
      action: needsPassword ? "Replace link" : "Verify user",
      run: async () => {
        setVerification(undefined);
        const link = await verifyAppUser(deploymentId, user.userId, email, needsPassword);
        onChanged();
        setVerification(link ? {
          text: `Verified ${email}. Share this link privately. Anyone with it can set the password until ${new Date(link.expiresAt * 1000).toLocaleString()}.`,
          url: link.url,
          label: "Password setup link",
        } : { text: `You verified ${email}. The account is active.` });
      },
    });
  };

  const verify = (user: AppUser) => {
    const { email } = user;
    if (!email) return;
    const delivery = localMailbox
      ? `This server sends no email. Copy the link and share it only with ${email}.`
      : `Konae will email a new link to ${email}.`;
    const effect = user.state === "active"
      ? "Choosing a new password verifies the address and ends previous sessions. The current password works until then."
      : "The new link replaces the previous verification link. Choosing a password activates the account.";
    confirm.ask({
      title: localMailbox ? "Create a verification link?" : "Send a verification link?",
      description: `${delivery} ${effect}`,
      action: localMailbox ? "Create link" : "Send link",
      run: async () => {
        setVerification(undefined);
        const result = await sendAppUserVerification(deploymentId, user.userId, email);
        reload();
        if (result.verified) {
          setVerification({ text: `${email} is verified.` });
        } else if (result.delivery === "local-mailbox") {
          setVerification({
            text: `No email left this server. Share this one-time link only with ${email}. It expires at ${new Date(result.expiresAt * 1000).toLocaleString()}.`,
            url: result.url,
          });
        } else {
          const kind = result.purpose === "recovery" ? "password reset" : "verification";
          setVerification({ text: `Queued a ${kind} link for ${email}. Refresh the list after they choose a password.` });
        }
      },
    });
  };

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
    <Card className="access-card account-list" role="group" aria-label="App accounts">
      <header className="access-card-head">
        <h3>App accounts</h3>
        <Button size="sm" variant="ghost" aria-label="Refresh app accounts" onClick={() => { setVerification(undefined); onChanged(); }}><RefreshCw size={13} /></Button>
        {!personal && <Button onClick={() => manage("create")}>Create user</Button>}
        <Select aria-label="Show app accounts" value={filter} onChange={(event) => { setFilter(event.target.value as "" | AppUserState); setCursors([undefined]); }}>
          {stateFilters.map((option) => <option key={option.value} value={option.value}>{option.label}</option>)}
        </Select>
      </header>
      {rows && rows.length > 0 && <p className="access-note">Two people can share a name, so each account shows its ID.{!personal && " Open as signs you in as that person, and Konae writes it to the installation's audit log."}</p>}
      {isFormTemplate && <p className="access-note">Choose an active account to read the form inbox. Receiving email notifications does not grant access.</p>}
      {isFormTemplate && list?.inboxError && <p role="alert">{list.inboxError} <Button size="sm" onClick={reload}>Retry</Button></p>}
      {verification && <div className="access-note" role="status">
        {verification.text}
        {verification.url && <CopyLine key={verification.url} label={verification.label ?? "Verification link"} text={verification.url} />}
        <Button size="sm" variant="ghost" onClick={() => setVerification(undefined)}>Dismiss</Button>
      </div>}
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
                    {!personal && user.email && user.state !== "suspended" && (!user.verified || user.needsPassword) &&
                      <Button size="sm" variant="primary" aria-label={`${user.needsPassword ? "Replace password link for" : "Verify user"} ${user.email}`} onClick={() => verifyAsOwner(user)}>
                        {user.needsPassword ? "Replace password link" : "Verify user"}
                      </Button>}
                    {!personal && user.email && !(user.emailVerified ?? user.verified) && !user.pendingInvitationId && user.state !== "suspended" &&
                      <Button size="sm" disabled={!mailReady} aria-label={`Send verification to ${user.email}`} onClick={() => verify(user)}>Send verification</Button>}
                    {user.email ? <Button size="sm" aria-label={`Manage passkeys for ${user.email}`} onClick={() => manage(user)}>Passkeys</Button> : <Button size="sm" onClick={() => setSelectedId(selectedId === user.userId ? "" : user.userId)}>Passkeys</Button>}
                    {!personal && user.email && user.state === "active" && <Button size="sm" variant="ghost" aria-label={`Open the app as ${user.email}`} onClick={() => void enter(user)}>Open as</Button>}
                    {user.state === "suspended"
                      ? <Button size="sm" aria-label={`Resume ${user.name ?? user.email}`} onClick={() => void resume(user)}>Resume</Button>
                      : <Button size="sm" variant="ghost" aria-label={`Suspend ${user.name ?? user.email}`} onClick={() => confirm.ask({
                        title: "Suspend this app account?",
                        description: `${user.name ?? user.email} · ${user.userId} will be signed out and cannot sign in until you resume the account. Their data and roles stay.`,
                        action: "Suspend app account", done: `${user.name ?? user.email} is suspended.`,
                        run: async () => { setInbox(""); await suspendAppUser(deploymentId, user.userId); setVerification(undefined); reload(); },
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
