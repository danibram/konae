import { QRCodeSVG } from "qrcode.react";
import { useEffect, useState } from "react";
import { listAppUsers, requestAppPasskey, type AppUser } from "../deployments/client";
import { Button, Dialog, Field, Input } from "./ui";
import { formatDate } from "./app-access";
import { message, signedOut, useAccessAction } from "./access-requests";
import { useConfirm } from "./useConfirm";

type Link = { enrollmentId: string; userId: string; name: string; url: string; expiresAt: number };
type Props = {
  deploymentId: string;
  onChanged: () => void;
  onSignedOut: () => void;
  onRemoved?: (name: string) => void;
  compact?: boolean;
  account?: AppUser;
};

async function readAccount(projectId: string, userId: string) {
  const page = await listAppUsers(projectId, { userId });
  const account = page.users.find((item) => item.userId === userId);
  if (!account) throw new Error("Could not confirm this account. Refresh the accounts list.");
  return account;
}

export function PersonalEnrollment({ deploymentId: projectId, onChanged, onRemoved, onSignedOut, compact, account }: Props) {
  const [name, setName] = useState("");
  const [link, setLink] = useState<Link>();
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [seconds, setSeconds] = useState(0);
  const [clerk, setClerk] = useState(false);
  const [reset, setReset] = useState(false);
  const [password, setPassword] = useState("");
  const [confirmed, setConfirmed] = useState("");
  const { busy, run } = useAccessAction(onSignedOut, setError);
  const confirm = useConfirm(onSignedOut);

  useEffect(() => {
    if (!link) return;
    let live = true;
    const check = async () => {
      try {
        const result = await readAccount(projectId, link.userId);
        if (!live || result.enrollmentId === link.enrollmentId) return;
        setLink(undefined);
        setNotice(result.state === "active" && result.passkeys.length ? "Passkey registered." : "This link is no longer current.");
        onChanged();
      } catch (cause) {
        if (live) signedOut(cause) ? onSignedOut() : setError(message(cause));
      }
    };
    const timer = window.setInterval(() => {
      const remaining = link.expiresAt - Math.floor(Date.now() / 1000);
      setSeconds(remaining);
      if (remaining <= 0) {
        setLink(undefined);
        setNotice("The link expired. Issue a new one from the account list.");
        onChanged();
      }
    }, 1000);
    const poll = window.setInterval(() => { if (!document.hidden) void check(); }, 5000);
    window.addEventListener("focus", check);
    return () => {
      live = false;
      window.clearInterval(timer);
      window.clearInterval(poll);
      window.removeEventListener("focus", check);
    };
  }, [link, projectId, onChanged, onSignedOut]);

  const issue = (enter: boolean) => run(async () => {
    const tab = enter ? window.open("", "_blank") : null;
    if (tab) tab.opener = null;
    setNotice("");
    setLink(undefined);
    try {
      const next = await requestAppPasskey(projectId, reset ? "reset" : account ? "restart" : "enroll",
        account?.userId ?? name.trim(), reset ? { confirm: confirmed, password } : {});
      setReset(false);
      setConfirmed("");
      const user = await readAccount(projectId, next.userId);
      if (!next.enrollmentId || user.enrollmentId !== next.enrollmentId) throw new Error("The link changed. Check the account before trying again.");
      setLink(next);
      setSeconds(next.expiresAt - Math.floor(Date.now() / 1000));
      setName("");
      if (tab) tab.location.replace(next.url);
      else if (enter) setNotice("Open the link below to complete registration.");
      if (!compact) onChanged();
    } catch (cause) {
      tab?.close();
      throw cause;
    } finally { setPassword(""); }
  });

  const userId = link?.userId ?? account?.userId;
  const cancel = () => run(async () => {
    if (!userId) return;
    const enrollmentId = link?.enrollmentId ?? account?.enrollmentId;
    if (!enrollmentId) throw new Error("Refresh this account to check its current link.");
    await requestAppPasskey(projectId, "cancel", userId, { key: enrollmentId });
    const updated = await readAccount(projectId, userId);
    if (updated.enrollmentExpiresAt) throw new Error("A link is still active. Refresh this account.");
    setLink(undefined);
    setNotice("Link cancelled.");
    onChanged();
  });
  const prepareReset = () => run(async () => {
    const response = await fetch("/_konae/owner/config", { cache: "no-store" });
    if (!response.ok) throw new Error("Could not check the owner's sign-in method.");
    setClerk((await response.json()).mode === "clerk");
    setReset(true);
  });
  const personal = account?.email === null;
  return <div className="personal-enrollment">
    {!account && !link && <>
      <Field label="Display name" help={compact ? undefined : "A new account starts with a new ID. To keep existing data, select the account below."}>
        <Input value={name} onChange={(event) => setName(event.target.value)} maxLength={64} autoComplete="off" />
      </Field>
      <div className="access-actions">
        <Button variant="primary" loading={busy} disabled={!name.trim()} onClick={() => void issue(true)}>Create my account and enter</Button>
        {!compact && <Button disabled={busy || !name.trim()} onClick={() => void issue(false)}>Invite without email</Button>}
      </div>
    </>}
    {account && <>
      <strong>{account.name} · <code>{account.userId}</code></strong>
      {account.passkeys.map((key) => <div key={key.id} className="access-actions">
        <span>{key.rp} · {formatDate(key.createdAt)} · <code>{key.id}</code></span>
        <Button size="sm" onClick={() => confirm.ask({
          title: "Revoke this passkey?",
          description: "This ends the account's sessions and cancels pending links. A personal account with no keys left needs a reset.",
          action: "Revoke passkey",
          run: async () => {
            await requestAppPasskey(projectId, "revoke", account.userId, { key: key.id });
            const updated = await readAccount(projectId, account.userId);
            if (updated.passkeys.some((item) => item.id === key.id)) throw new Error("The key is still registered.");
            onChanged();
          },
        })}>Revoke</Button>
      </div>)}
      {!link && personal && <div className="access-actions">
        {account.state === "pending" && !account.credentials?.length && <Button loading={busy} onClick={() => void issue(false)}>Replace enrollment link</Button>}
        {account.enrollmentExpiresAt && <Button disabled={busy} onClick={() => void cancel()}>Cancel link</Button>}
        {!account.credentials?.length && <Button disabled={busy} onClick={() => confirm.ask({
          title: `Remove ${account.name}?`,
          description: "Nobody has used this account. Its link stops working and the account leaves the list. Rows you added for it stay.",
          action: "Remove account",
          run: async () => {
            await requestAppPasskey(projectId, "remove", account.userId);
            const { users } = await listAppUsers(projectId, { userId: account.userId });
            if (users.some((user) => user.userId === account.userId)) throw new Error("The account is still in the list. Refresh and try again.");
            onChanged();
            onRemoved?.(account.name);
          },
        })}>Remove account</Button>}
        {(account.state === "active" || (account.state === "pending" && !!account.credentials?.length)) && <Button disabled={busy} onClick={() => void prepareReset()}>Reset lost passkeys</Button>}
      </div>}
    </>}
    {link && <div className="access-keys">
      <strong>{link.name} · {new URL(link.url).host}</strong>
      {!account && <small>Account ID <code>{link.userId}</code></small>}
      <p className="access-note">Anyone with this link can take control of this account. It works once and expires in {Math.ceil(seconds / 60)} min.</p>
      {!compact && <QRCodeSVG value={link.url} size={184} marginSize={4} title="Scan to register a passkey" />}
      <div className="access-actions">
        <a target="_blank" rel="noreferrer" href={link.url}>Open on this device</a>
        {!compact && <Button size="sm" onClick={() => void run(async () => { await navigator.clipboard.writeText(link.url); setNotice("Link copied."); })}>Copy link</Button>}
        {!compact && !account && <Button size="sm" disabled={busy} onClick={() => {
          setLink(undefined);
          setNotice("The previous link still works until it expires. To cancel it, open Passkeys beside that account.");
        }}>Invite another person</Button>}
        <Button size="sm" disabled={busy} onClick={() => void cancel()}>Cancel link</Button>
      </div>
    </div>}
    {notice && <p className="access-note" role="status">{notice}</p>}
    {error && !reset && <div className="access-error" role="alert">{error}</div>}
    {reset && account && <Dialog title="Reset lost passkeys?" description="All keys and sessions will stop working. Whoever opens the new link can take over this account and access its data."
      onClose={() => { if (!busy) { setReset(false); setPassword(""); setConfirmed(""); setError(""); } }}
      footer={<Button variant="danger" loading={busy} disabled={confirmed !== account.userId || (!clerk && !password)} onClick={() => void issue(false)}>Reset and issue link</Button>}>
      <div className="ui-dialog-body personal-enrollment">
        <Field label={`Enter the ID of ${account.name}`} help={account.userId}><Input value={confirmed} onChange={(e) => setConfirmed(e.target.value)} /></Field>
        {clerk ? <p>You need a sign-in to Konae from the last five minutes. Sign out and in again if yours is older.</p> : <Field label="Your Konae password"><Input type="password" autoComplete="current-password" value={password} onChange={(e) => setPassword(e.target.value)} /></Field>}
        {error && <div className="access-error" role="alert">{error}</div>}
      </div>
    </Dialog>}
    {confirm.dialog}
  </div>;
}
