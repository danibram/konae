import { useState } from "react";
import {
  createAppInvitations, enableAccountMethod, listAppUsers, managePasskey,
  type AppUser, type PasskeyLink, type SignInMethods,
} from "../deployments/client";
import { accountChoice, canResetPasskeys, formatDate, invitationResultMessage, passkeyAction } from "./app-access";
import { useAccessAction } from "./access-requests";
import { CopyLine } from "./IntegrationsView";
import { PasskeyEnrollment } from "./PersonalEnrollment";
import { Button, Dialog, Field, Input } from "./ui";

type Props = {
  deploymentId: string;
  signIn: Pick<SignInMethods, "methods">;
  mailReady: boolean;
  user?: AppUser;
  onChanged: () => void;
  onClose: () => void;
  onSignedOut: () => void;
};

type Result = { link: PasskeyLink } | { text: string; invitation?: string };

export function AccountPasskeyDialog({ deploymentId, signIn, mailReady, user, onChanged, onClose, onSignedOut }: Props) {
  const [name, setName] = useState("");
  const [email, setEmail] = useState("");
  const [result, setResult] = useState<Result>();
  const [error, setError] = useState("");
  const [confirmed, setConfirmed] = useState("");
  const { busy, run } = useAccessAction(onSignedOut, setError);
  const passkeysOnly = accountChoice(signIn.methods) === "personal";
  const canReset = user && canResetPasskeys(user, passkeysOnly);
  const action = user && passkeyAction(user, passkeysOnly);
  const credentials = user?.credentials ?? [];
  const enrollmentId = user?.enrollmentId;
  const needsKeys = !signIn.methods.includes("passkey");
  const address = email.trim().toLowerCase();

  async function invite() {
    const { results: [invitation] } = await createAppInvitations(deploymentId, [address], crypto.randomUUID(), name.trim());
    if (invitation.status !== "invited") throw Error(invitationResultMessage(invitation).text);
    let cursor: string | undefined;
    do {
      const page = await listAppUsers(deploymentId, { cursor, limit: 100 });
      if (page.users.some(row => row.email === address && row.pendingInvitationId === invitation.invitationId)) {
        setResult({ text: invitationResultMessage(invitation).text, invitation: invitation.acceptUrl });
        return;
      }
      cursor = page.nextCursor ?? undefined;
    } while (cursor);
    throw Error("Could not confirm the invitation. Check the accounts list before trying again.");
  }

  function change(operation: Parameters<typeof managePasskey>[1] | "invite", key?: string, form?: FormData) {
    if (busy) return;
    void run(async () => {
      try {
        if (operation === "invite") return await invite();
        if (operation !== "cancel" && operation !== "revoke") await enableAccountMethod(deploymentId, "passkey");
        const link = await managePasskey(deploymentId, operation, user?.userId ?? name.trim(), {
          key, email: address || undefined,
          confirm: form?.get("confirm")?.toString(), password: form?.get("password")?.toString(),
        });
        setResult(link ? { link } : { text: operation === "cancel" ? "Link cancelled." : "Passkey revoked." });
      } finally {
        onChanged();
      }
    });
  }

  return <Dialog title={user ? "Manage passkeys" : "Create user"}
    description={user ? [user.name, user.email !== user.name && user.email].filter(Boolean).join(" · ") : "Create an account for this app."}
    onClose={() => { if (!busy) onClose(); }}
    footer={<Button disabled={busy} onClick={onClose}>{result ? "Done" : "Close"}</Button>}>
    <div className="ui-dialog-body account-keys">
      {error && <div className="access-error" role="alert">{error}</div>}
      {result && ("link" in result
        ? <PasskeyEnrollment deploymentId={deploymentId} link={result.link} onSignedOut={onSignedOut}
          onFinished={text => { setResult({ text }); onChanged(); }} />
        : <>
          <p role="status">{result.text}</p>
          {result.invitation && <CopyLine label="Invitation link" text={result.invitation} />}
        </>)}
      {!result && !user && <form onSubmit={event => {
        event.preventDefault();
        const submitter = (event.nativeEvent as SubmitEvent).submitter;
        change(submitter?.getAttribute("value") === "invite" ? "invite" : "enroll");
      }}>
        <Field label="Display name">
          <Input required maxLength={100} value={name} onChange={event => setName(event.target.value)} />
        </Field>
        <Field label="Email (optional)" help="A passkey link works without email. It does not verify the address.">
          <Input type="email" autoComplete="off" value={email} onChange={event => setEmail(event.target.value)} />
        </Field>
        {needsKeys && <p className="access-note">Creating a passkey turns on passkey sign-in for the app. It stays on while an account depends on it.</p>}
        <Button type="submit" variant="primary" loading={busy} disabled={!name.trim()}>
          {needsKeys ? "Turn on passkeys and create user" : "Create user and register passkey"}
        </Button>
        {address && (mailReady ? <>
          <p className="access-note">{passkeysOnly
            ? "You can also email an invitation to register a passkey."
            : needsKeys ? "An email invitation lets this person choose a password." : "An email invitation lets this person choose a password or register a passkey."}</p>
          <Button type="submit" value="invite" disabled={busy || !name.trim()}>Send invitation</Button>
        </> : <p className="access-note">Mail is unavailable. Share the passkey link directly.</p>)}
      </form>}
      {!result && user && <>
        <small className="access-note">Account ID · {user.userId}</small>
        {credentials.length > 0 && <ul className="access-keys">
          {credentials.map(key => <li key={key.id}>
            <strong>{key.rp}</strong>
            <small>{key.id.slice(0, 10)} · Created {formatDate(key.created)}</small>
            {key.used && <small>Last used {formatDate(key.used)}</small>}
            {key.revoked ? <small>Revoked {formatDate(key.revoked)}</small> :
              <Button size="sm" disabled={busy} onClick={() => {
                if (window.confirm(user.passkeys.length === 1 && canReset
                  ? "Revoke the last passkey? This locks the account until you reset access."
                  : "Revoke this passkey and end all sessions and enrollment links for this user?"))
                  change("revoke", key.id);
              }}>Revoke</Button>}
          </li>)}
        </ul>}
        {user.state === "suspended" && <p>Resume this user before registering a passkey.</p>}
        {action && needsKeys && <p className="access-note">This turns on passkey sign-in for the app. Existing sign-in methods stay available.</p>}
        {action === "restart" && <>
          <p className="access-note">The first passkey needs no sign-in. This cancels earlier enrollment links, invitations and password setup links.</p>
          <Button variant="primary" loading={busy} onClick={() => change("restart")}>
            {user.enrollmentId ? "Replace enrollment link" : "Create first passkey"}
          </Button>
        </>}
        {action === "add" && <>
          <p className="access-note">Open this link in a browser where you have signed in to the app with this account.</p>
          <Button variant="primary" loading={busy} onClick={() => change("add")}>Add passkey</Button>
        </>}
        {enrollmentId && <Button disabled={busy} onClick={() => change("cancel", enrollmentId)}>Cancel link</Button>}
        {!action && !canReset && user.state !== "suspended" && <p>{user.pendingInvitationId
          ? "Resend the invitation from the invitation list."
          : "Complete account setup before adding a passkey."}</p>}
        {canReset && action !== "restart" && <details>
          <summary>Reset access</summary>
          <p>This revokes every passkey and ends all sessions. The new link lets you take over this account.</p>
          <form onSubmit={event => {
            event.preventDefault();
            const form = new FormData(event.currentTarget);
            event.currentTarget.reset();
            setConfirmed("");
            change("reset", undefined, form);
          }}>
            <Field label="Enter the account ID"><Input required name="confirm" autoComplete="off" value={confirmed} onChange={event => setConfirmed(event.target.value)} /></Field>
            <Field label="Your Konae password" help="With Clerk, sign in again first and leave this blank.">
              <Input name="password" type="password" autoComplete="current-password" />
            </Field>
            <Button type="submit" variant="danger" loading={busy} disabled={confirmed !== user.userId}>Revoke all and issue link</Button>
          </form>
        </details>}
      </>}
    </div>
  </Dialog>;
}
