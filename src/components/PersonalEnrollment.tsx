import { QRCodeSVG } from "qrcode.react";
import { useEffect, useState } from "react";
import { KeyRound } from "lucide-react";
import { listAppUsers, managePasskey, type PasskeyLink } from "../deployments/client";
import { Button, Field, Input } from "./ui";
import { message, signedOut, useAccessAction } from "./access-requests";

type Props = {
  deploymentId: string;
  onChanged: () => void;
  onSignedOut: () => void;
};

type LinkProps = Omit<Props, "onChanged"> & {
  link: PasskeyLink;
  onFinished: (notice: string) => void;
};

export function PasskeyEnrollment({ deploymentId, link, onFinished, onSignedOut }: LinkProps) {
  const [error, setError] = useState("");
  const [copied, setCopied] = useState(false);
  const { busy, run } = useAccessAction(onSignedOut, setError);
  const { user, enrollmentId, url, expiresAt } = link;
  const address = new URL(url);

  useEffect(() => {
    let live = true;
    const check = async () => {
      if (document.hidden || busy) return;
      try {
        const { users } = await listAppUsers(deploymentId, { userId: user.userId });
        const current = users.find(row => row.userId === user.userId);
        if (!live || current?.enrollmentId === enrollmentId) return;
        const registered = current?.state === "active" && !current.enrollmentId
          && current.passkeys.some(key => !user.passkeys.some(previous => previous.id === key.id));
        onFinished(registered ? "Passkey registered." : "This link is no longer active.");
      } catch (cause) {
        if (live) signedOut(cause) ? onSignedOut() : setError(message(cause));
      }
    };
    const timer = window.setTimeout(() => onFinished("The link expired. Open Passkeys to issue another."), expiresAt * 1000 - Date.now());
    const poll = window.setInterval(check, 5000);
    window.addEventListener("focus", check);
    return () => {
      live = false;
      window.clearTimeout(timer);
      window.clearInterval(poll);
      window.removeEventListener("focus", check);
    };
  }, [deploymentId, user, enrollmentId, expiresAt, busy, onFinished, onSignedOut]);

  return <div className="personal-enrollment">
    <strong>{user.name}{user.email && user.email !== user.name && " · " + user.email}</strong>
    <p className="access-note">{user.state === "active"
      ? "Sign in to the app with this account in the browser that opens the link."
      : "Scan with your phone or open the link here. Anyone with this link can register a passkey and enter the app without signing in first. Share it privately."}</p>
    <QRCodeSVG value={url} size={184} marginSize={4} title="Scan to register a passkey" />
    <a className="ui-button ui-button-primary ui-button-md" href={url} target="_blank" rel="noreferrer">
      <KeyRound size={15} /> Create passkey on {address.hostname}
    </a>
    <div className="access-actions">
      <Button disabled={busy} onClick={() => void run(async () => {
        await navigator.clipboard.writeText(url);
        setCopied(true);
      })}>{copied ? "Link copied" : "Copy link"}</Button>
      <Button disabled={busy} onClick={() => void run(async () => {
        await managePasskey(deploymentId, "cancel", user.userId, { key: enrollmentId });
        onFinished("Link cancelled.");
      })}>Cancel link</Button>
    </div>
    <p className="access-note">This link works once and expires on {new Date(expiresAt * 1000).toLocaleString()}.</p>
    {error && <div className="access-error" role="alert">{error}</div>}
  </div>;
}

export function PersonalEnrollment({ deploymentId, onChanged, onSignedOut }: Props) {
  const [name, setName] = useState("");
  const [link, setLink] = useState<PasskeyLink>();
  const [error, setError] = useState("");
  const { busy, run } = useAccessAction(onSignedOut, setError);

  const issue = () => run(async () => {
    const tab = window.open("", "_blank");
    if (tab) tab.opener = null;
    try {
      const next = await managePasskey(deploymentId, "enroll", name.trim());
      if (!next) throw Error("Could not confirm the passkey link.");
      setLink(next);
      if (tab) tab.location.replace(next.url);
    } catch (cause) {
      tab?.close();
      throw cause;
    }
  });

  if (link) return <PasskeyEnrollment deploymentId={deploymentId} link={link} onFinished={onChanged} onSignedOut={onSignedOut} />;
  return <div className="personal-enrollment">
    <Field label="Display name">
      <Input value={name} onChange={(event) => setName(event.target.value)} maxLength={100} autoComplete="off" />
    </Field>
    <Button variant="primary" loading={busy} disabled={!name.trim()} onClick={() => void issue()}>Create my account and enter</Button>
    {error && <div className="access-error" role="alert">{error}</div>}
  </div>;
}
