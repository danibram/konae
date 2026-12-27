import { useState } from "react";
import { KeyRound } from "lucide-react";
import {
  createAppInvitations, enableAccountMethod, listAppUsers, managePasskey,
  type AppUser, type SignInMethods,
} from "../deployments/client";
import { accountChoice, canResetPasskeys, formatDate, invitationResultMessage } from "./app-access";
import { message } from "./access-requests";
import { CopyLine } from "./IntegrationsView";
import { Button, Dialog, Field, Input } from "./ui";

type Props = {
  deploymentId: string;
  signIn: Pick<SignInMethods, "methods">;
  mailReady: boolean;
  user?: AppUser;
  onChanged: () => void;
  onClose: () => void;
};

export function AccountPasskeyDialog({ deploymentId, signIn, mailReady, user, onChanged, onClose }: Props) {
  const [name, setName] = useState("");
  const [email, setEmail] = useState("");
  const [link, setLink] = useState("");
  const [notice, setNotice] = useState("");
  const [invitation, setInvitation] = useState("");
  const [error, setError] = useState("");
  const [newAccount, setNewAccount] = useState(false);
  const [busy, setBusy] = useState(false);
  const [confirmed, setConfirmed] = useState("");
  const passkeysOnly = accountChoice(signIn.methods) === "personal";
  const canReset = user && canResetPasskeys(user, passkeysOnly);
  const credentials = user?.credentials ?? [];
  const active = credentials.filter(key => !key.revoked);
  const needsEmail = !signIn.methods.includes("password");
  const needsKeys = !signIn.methods.includes("passkey");
  const invite = email.trim() !== "";
  const done = Boolean(link || notice);

  async function change(action: Parameters<typeof managePasskey>[1] | "invite", key?: string, form?: FormData) {
    if (busy) return;
    setBusy(true);
    setLink("");
    setError("");
    try {
      if (action === "invite") {
        await enableAccountMethod(deploymentId, "password");
        const address = email.trim().toLowerCase();
        const { results: [result] } = await createAppInvitations(deploymentId, [address], crypto.randomUUID(), name.trim());
        if (result.status !== "invited") throw Error(invitationResultMessage(result).text);
        let cursor: string | undefined;
        do {
          const page = await listAppUsers(deploymentId, { cursor, limit: 100 });
          if (page.users.some(row => row.email === address)) {
            setNotice(invitationResultMessage(result).text);
            setInvitation(result.acceptUrl ?? "");
            return;
          }
          cursor = page.nextCursor ?? undefined;
        } while (cursor);
        throw Error("Could not confirm the invitation. Check the accounts list before trying again.");
      }
      if (action === "enroll" || action === "add") await enableAccountMethod(deploymentId, "passkey");
      const url = await managePasskey(deploymentId, action, user?.userId ?? name.trim(), {
        key, confirm: String(form?.get("confirm") ?? ""), password: String(form?.get("password") ?? ""),
      });
      setNewAccount(action === "enroll" || action === "restart");
      setLink(url);
    } catch (cause) {
      setError(message(cause));
    } finally {
      setBusy(false);
      onChanged();
    }
  }

  return <Dialog title={user ? "Manage passkeys" : "Create user"}
    description={user ? [user.displayName, user.email].filter(Boolean).join(" · ") : "Create an account for this app."}
    onClose={() => { if (!busy) onClose(); }}
    footer={<Button disabled={busy} onClick={onClose}>{done ? "Done" : "Close"}</Button>}>
    <div className="ui-dialog-body account-keys">
      {error && <div className="access-error" role="alert">{error}</div>}
      {notice && <p role="status">{notice}</p>}
      {invitation && <CopyLine label="Invitation link" text={invitation} />}
      {link && <>
        <p>{link.includes("#add=")
          ? "Sign in to the app with this account, then open the link in the same browser."
          : "Anyone with this link can register a passkey for this account. Share it privately."} The link works once and expires in {newAccount ? "7 days" : "10 minutes"}.</p>
        <a className="ui-button ui-button-primary ui-button-md" href={link} target="_blank" rel="noreferrer">
          <KeyRound size={15} /> Create passkey on {new URL(link).hostname}
        </a>
        <CopyLine label="One-time enrollment link" text={link} />
      </>}
      {!done && !user && <form onSubmit={event => {
        event.preventDefault();
        void change(invite ? "invite" : "enroll");
      }}>
        <Field label="Display name">
          <Input required maxLength={100} value={name} onChange={event => setName(event.target.value)} />
        </Field>
        <Field label="Email (optional)" help="Leave blank to create a user with just a passkey.">
          <Input type="email" autoComplete="off" value={email} onChange={event => setEmail(event.target.value)} />
        </Field>
        {invite ? <>
          {needsEmail && <p>This will enable email and password sign-in alongside passkeys. Only people you invite can join.</p>}
          <p className="access-note">{mailReady
            ? needsKeys ? "The link in the email lets them choose a password." : "The link in the email lets them choose a password or create a passkey."
            : "Set up mail to send invitations, or leave the email blank."}</p>
        </> : needsKeys && <p className="access-note">Passkeys are off in this app. Creating this user turns them on for everyone, and they stay on while an account signs in only with a passkey. To keep them off, enter an email.</p>}
        <Button type="submit" variant="primary" loading={busy} disabled={!name.trim() || (invite && !mailReady)}>
          {invite ? (needsEmail ? "Enable email and invite" : "Send invitation") : needsKeys ? "Turn on passkeys and create user" : "Create user and register passkey"}
        </Button>
      </form>}
      {!done && user && <>
        <small className="access-note">Account ID · {user.userId}</small>
        {credentials.length > 0 && <ul className="access-keys">
          {credentials.map(key => <li key={key.id}>
            <strong>{key.rp}</strong>
            <small>{key.id.slice(0, 10)} · Created {formatDate(key.created)}</small>
            {key.used && <small>Last used {formatDate(key.used)}</small>}
            {key.revoked ? <small>Revoked {formatDate(key.revoked)}</small> :
              <Button size="sm" disabled={busy} onClick={() => {
                if (window.confirm(active.length === 1 && canReset
                  ? "Revoke the last passkey? This locks the account until you reset access."
                  : "Revoke this passkey and end all sessions and enrollment links for this user?"))
                  void change("revoke", key.id);
              }}>Revoke</Button>}
          </li>)}
        </ul>}
        {user.state === "suspended" ? <p>Resume this user before registering a passkey.</p>
          : user.state === "pending" && user.email && !canReset ? <p>{passkeysOnly
            ? "This person has not accepted the invitation. Resend it from the invitation list."
            : "The user must finish email verification first."}</p>
          : <>
            {user.state === "active" && (user.email || active.length > 0) && <>
              {needsKeys && <EnableNote />}
              <p className="access-note">The user must sign in to this account to register a new passkey.</p>
              <Button variant="primary" loading={busy} onClick={() => void change("add")}>Add passkey</Button>
            </>}
            {canReset && (!user.email && user.state === "pending" && !credentials.length ?
              <Button loading={busy} onClick={() => void change("restart")}>Replace enrollment link</Button> :
              <details>
                <summary>Reset access</summary>
                <p>This revokes every passkey and ends all sessions. The new link lets you take over this account.</p>
                <form onSubmit={event => {
                  event.preventDefault();
                  const form = new FormData(event.currentTarget);
                  event.currentTarget.reset();
                  setConfirmed("");
                  void change("reset", undefined, form);
                }}>
                  <Field label="Enter the account ID"><Input required name="confirm" autoComplete="off" value={confirmed} onChange={event => setConfirmed(event.target.value)} /></Field>
                  <Field label="Your Konae password" help="With Clerk, sign in again first and leave this blank.">
                    <Input name="password" type="password" autoComplete="current-password" />
                  </Field>
                  <Button type="submit" variant="danger" loading={busy} disabled={confirmed !== user.userId}>Revoke all and issue link</Button>
                </form>
              </details>)}
          </>}
      </>}
    </div>
  </Dialog>;
}

function EnableNote() {
  return <p className="access-note">This adds passkeys to the app's sign-in page. Existing sign-in methods stay available.</p>;
}
