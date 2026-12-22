import { Check, Copy, ExternalLink, Globe2 } from "lucide-react";
import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { clearDomain, domainTrafficTarget, readDomain, setDomain, type DomainView } from "../deployments/domains";
import { hostnameLabel, readGeneratedAddress, setHostname, type HostnameMove } from "../deployments/hostnames";
import { isSharedOriginRefusal, pathAddressLabel, pathNeedsDomain, readPath, setPath, type PathChange, type PathView } from "../deployments/paths";
import { checkHostname } from "../lib/domain-name";
import { checkPathName } from "../lib/path-name";
import { isSettingChanged } from "../deployments/client";
import { usePublishedSetting } from "./use-published-setting";
import { isSignedOutError } from "./owner-session";
import { Badge, Button, EmptyState, Field, Input, LoadingBlock, Switch } from "./ui";
import { message as errorText } from "./access-requests";
import "./settings.css";

type Props = {
  projectId: string;
  deploymentId?: string;
  usesPasskeys: boolean;
  usesGoogle: boolean;
  onSignedOut: () => void;
  onAddressMoved: (url: string) => void;
  onDeploy: () => void;
};

function useAddressSetting<Name extends string, View extends Record<Name, string | null>, Confirmation>(
  deploymentId: string | undefined, read: (id: string) => Promise<View>, nameField: Name, onSignedOut: () => void,
) {
  const [name, setName] = useState("");
  const [notice, setNotice] = useState("");
  const [signedOut, setSignedOut] = useState(false);
  const [confirmation, setConfirmation] = useState<Confirmation | null>(null);
  const confirmationRef = useRef<HTMLElement>(null);
  const noticeRef = useRef<HTMLParagraphElement>(null);
  const reportSignedOut = useCallback(() => { setSignedOut(true); onSignedOut(); }, [onSignedOut]);
  const syncName = useCallback((value: View | null, source: "load" | "write") => {
    if (value) setName(value[nameField] ?? "");
    if (source === "write") setConfirmation(null);
  }, [nameField]);
  const setting = usePublishedSetting(deploymentId, read, reportSignedOut, { onRead: syncName, holdWhileReading: true });
  useEffect(() => { if (confirmation) confirmationRef.current?.focus(); }, [confirmation]);
  useEffect(() => { if (notice) noticeRef.current?.focus(); }, [notice]);
  return { ...setting, name, setName, notice, setNotice, signedOut, reportSignedOut, confirmation, setConfirmation, confirmationRef, noticeRef };
}

export function AddressSettings({ projectId, deploymentId, usesPasskeys, usesGoogle, onSignedOut, onAddressMoved, onDeploy }: Props) {
  const [inputError, setInputError] = useState("");
  const inputRef = useRef<HTMLInputElement>(null);
  const { state: view, setState: setView, name: hostname, setName: setHostname, signedOut, reportSignedOut: signedOutOfDomain,
    busy, pending: loading, error, errorRef, save, setError, retry, notice, setNotice, noticeRef, confirmation, setConfirmation, confirmationRef } =
    useAddressSetting<"hostname", DomainView, { kind: "replace" | "remove" | "passkeys"; hostname: string }>(deploymentId, readDomain, "hostname", onSignedOut);
  useEffect(() => { if (inputError) inputRef.current?.focus(); }, [inputError]);

  const perform = (operation: "set" | "remove" | "passkeys", nextHostname: string) => {
    if (!deploymentId || busy) return;
    setNotice("");
    const notObserved = "The domain does not show the change yet. Reload the editor and check it again.";
    return save(async () => {
      if (operation === "passkeys") return setDomain(deploymentId, nextHostname, nextHostname, view?.passkeyHost === "custom" ? "generated" : "custom");
      if (operation === "set") return setDomain(deploymentId, nextHostname, view?.hostname ?? null);
      await clearDomain(deploymentId, view?.hostname ?? null);
      return null;
    }, {
      prepare(observed, written) {
        if (observed.deploymentId !== deploymentId) throw new Error(notObserved);
        const dns = written?.hostname === observed.hostname && written?.record?.name === observed.record?.name
          && written?.record?.value === observed.record?.value && written?.status === observed.status ? written?.dns : undefined;
        return dns ? { ...observed, dns } : observed;
      },
      confirm(observed, written) {
        if (observed.hostname !== (written?.hostname ?? null)) throw new Error(notObserved);
        if (operation === "passkeys") {
          if (!observed.passkeyOrigin || observed.passkeyHost !== written?.passkeyHost || observed.passkeyHost === view?.passkeyHost) throw new Error(notObserved);
          setNotice(`Passkey sign-in now uses ${observed.passkeyOrigin}. Check access under Users.`);
          return;
        }
        setNotice(operation === "remove"
          ? "Domain removed. The generated address still works."
          : observed.status === "active"
            ? "Ownership verified. Your hosting provider must also connect traffic and HTTPS."
            : "Ownership is still pending. Check the TXT record below and try again.");
      } });
  };

  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (!view || busy) return;
    const checked = checkHostname(hostname, view.rules ?? { suffix: "", installationHosts: [] });
    if (!checked.ok) {
      setInputError(/:\/\/|[/?#]/.test(hostname) ? "Enter only the hostname, without https:// or a path." : checked.message);
      return;
    }
    setInputError("");
    if (view.passkeyHost === "custom" && view.hostname !== checked.hostname) {
      setInputError("Switch passkey sign-in to the generated address before replacing this domain.");
      return;
    }
    if (view.hostname && view.hostname !== checked.hostname) {
      setError("");
      setConfirmation({ kind: "replace", hostname: checked.hostname });
    } else void perform("set", checked.hostname);
  };

  if (!deploymentId) return <EmptyState className="settings-empty" icon={<Globe2 size={24} />} title="No address yet" description="The app gets its address the first time you deploy it. Then you can rename it or add your own domain here." action={<Button variant="primary" onClick={onDeploy}>Deploy</Button>} />;

  return <div className="address-settings" aria-busy={busy || loading}>
        {loading && <LoadingBlock label="Reading addresses" rows={2} />}
        {error && <p className="domain-error" role="alert" tabIndex={-1} ref={errorRef}>{error}</p>}
        {!loading && !view && !signedOut && <Button onClick={retry}>Retry loading</Button>}
        {!loading && view && <>
          <section className="domain-step" aria-label="Generated address">
            <h3>Address</h3>
            <a className="domain-address" href={view.generatedUrl} target="_blank" rel="noreferrer">{view.generatedUrl}<ExternalLink size={14} /></a>
            <p>Always on. Change the name to get a shorter address.</p>
            <GeneratedAddressName key={deploymentId} projectId={projectId} deploymentId={deploymentId} url={view.generatedUrl} usesPasskeys={usesPasskeys} usesGoogle={usesGoogle} disabled={busy || signedOut} onSignedOut={signedOutOfDomain} onMoved={(url) => { setView((current) => current && { ...current, generatedUrl: url }); onAddressMoved(url); }} />
          </section>
          <section className="domain-step" aria-label="Custom domain">
            <h3>Your own domain</h3>
            <div className="domain-status"><Badge tone={view.status === "active" ? "success" : view.status === "pending" ? "warning" : "neutral"}>{view.status === "active" ? "Ownership verified" : view.status === "pending" ? "Waiting for TXT" : "No custom domain"}</Badge></div>
            <form onSubmit={submit} className="domain-form">
              <Field label="Domain" help={inputError || "Use a hostname such as notes.example.org, without https:// or a path."}>
                <Input ref={inputRef} value={hostname} aria-invalid={Boolean(inputError) || undefined} onChange={(event) => { setHostname(event.target.value); setConfirmation(null); setError(""); setInputError(""); }} autoCapitalize="none" autoCorrect="off" spellCheck={false} autoComplete="off" placeholder="notes.example.org" disabled={busy || signedOut} />
              </Field>
              <Button type="submit" variant="primary" loading={busy} disabled={signedOut || Boolean(confirmation)}>{view.hostname === hostname.trim().toLowerCase() ? view.status === "active" ? "Refresh domain status" : "Check TXT record" : view.hostname ? "Change domain" : "Add domain"}</Button>
            </form>
            {notice && <p className="domain-notice" role="status" tabIndex={-1} ref={noticeRef}>{notice}</p>}
            {view.hostname && view.record && <>
              <section className="domain-step" aria-label="DNS ownership record">
                <h4>1. Prove you own {view.hostname}</h4>
                <p>Add this TXT record at your DNS provider. DNS updates can take a while to arrive.</p>
                <dl className="domain-record">
                  <div><dt>Type</dt><dd>TXT</dd></div>
                  <CopyRecord key={view.record.name} label="Name" value={view.record.name} />
                  <CopyRecord key={view.record.value} label="Value" value={view.record.value} />
                </dl>
                <p>Some providers append your domain to the name. Enter the part before your zone, so the final name matches the full name above.</p>
                {view.dns && <p className="domain-dns-result" role="status">{view.dns}</p>}
                {view.status === "active" && <p>This hostname is verified. It stays verified until you remove it; refreshing does not check the TXT again.</p>}
              </section>
              <TrafficInstructions view={view} />
              <p className="domain-portability">Moving this app to another machine issues a new TXT token. Verify it at the destination before switching traffic.</p>
              {view.status === "active" && view.url && <a className="domain-address" href={view.url} target="_blank" rel="noreferrer">Open domain<ExternalLink size={14} /></a>}
              {(usesPasskeys || view.passkeyHost === "custom") && view.passkeyHost && <>
                <p>Passkey sign-in and new enrollment links use {view.passkeyOrigin}. Verifying a domain does not move sign-in.</p>
                {view.status === "active" && <Button disabled={busy || signedOut} onClick={() => {
                  setError("");
                  setConfirmation({ kind: "passkeys", hostname: view.hostname! });
                }}>Use {view.passkeyHost === "custom" ? "generated address" : "custom domain"} for passkeys</Button>}
                {view.passkeyHost === "custom" && <p>Switch sign-in to the generated address before removing or replacing this domain.</p>}
              </>}
              <Button variant="danger" disabled={busy || signedOut || view.passkeyHost === "custom"} onClick={() => { setError(""); setConfirmation({ kind: "remove", hostname: view.hostname! }); }}>Remove domain</Button>
            </>}
            {confirmation && <section className="domain-confirm" aria-label="Confirm domain change" tabIndex={-1} ref={confirmationRef}>
              {confirmation.kind === "passkeys" ? <>
                <h4>Move passkey sign-in to {view.passkeyHost === "custom" ? view.generatedUrl : view.url}?</h4>
                <p>Check that the new address works over HTTPS first. Only passkeys registered there will work. People without one will need a reset from Users or an email sign-in. Replace pending links after the move.</p>
              </> : <>
                <h4>{confirmation.kind === "remove" ? "Remove this domain?" : "Replace the current domain?"}</h4>
                <p>{confirmation.kind === "remove" ? `${confirmation.hostname} will stop serving this app.` : `${view.hostname} will stop serving this app when you switch to ${confirmation.hostname}, even if the new TXT is still pending.`} People can open the generated address.</p>
              </>}
              <div className="domain-actions">
                <Button onClick={() => setConfirmation(null)} disabled={busy}>Cancel change</Button>
                <Button variant="danger" loading={busy} onClick={() => void perform(confirmation.kind === "replace" ? "set" : confirmation.kind, confirmation.hostname)}>{confirmation.kind === "passkeys" ? "Move passkey sign-in" : confirmation.kind === "remove" ? "Confirm removal" : "Replace domain"}</Button>
              </div>
            </section>}
          </section>
        </>}
        <PathAddress key={deploymentId} deploymentId={deploymentId} onSignedOut={onSignedOut} />
  </div>;
}

function GeneratedAddressName({ projectId, deploymentId, url, usesPasskeys, usesGoogle, disabled, onMoved, onSignedOut }: { usesPasskeys: boolean; usesGoogle: boolean; projectId: string; deploymentId: string; url: string; disabled: boolean; onMoved: (url: string) => void; onSignedOut: () => void }) {
  const current = hostnameLabel(url);
  const [name, setName] = useState(current);
  useEffect(() => { setName(current); }, [current]);
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [unobserved, setUnobserved] = useState<{ moved: HostnameMove; previousUrl: string } | null>(null);
  const confirmationRef = useRef<HTMLElement>(null);
  const errorRef = useRef<HTMLParagraphElement>(null);
  const alive = useRef(true);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  useEffect(() => { if (confirming) confirmationRef.current?.focus(); }, [confirming]);
  useEffect(() => { if (error) errorRef.current?.focus(); }, [error]);
  const wanted = name.trim().toLowerCase();
  const ready = Boolean(wanted) && wanted !== current;

  const move = async () => {
    if (disabled || busy) return;
    setBusy(true);
    setError("");
    try {
      const evidence = unobserved ?? { moved: await setHostname(deploymentId, wanted, new URL(url).hostname), previousUrl: url };
      if (!alive.current) return;
      setUnobserved(evidence);
      const readBack = await readGeneratedAddress(projectId, deploymentId);
      if (!alive.current) return;
      setConfirming(false);
      if (readBack) {
        setUnobserved(null);
        onMoved(readBack);
      }
      if (readBack !== evidence.moved.url) throw new Error("The address does not show the change yet. Reload the editor and check it again.");
      setNotice(`This app now answers at ${readBack}. ${evidence.previousUrl} redirects there.${usesGoogle ? ` Add ${evidence.moved.googleCallback} to the Google client's redirect URIs.` : ""}`);
    } catch (cause) {
      if (!alive.current) return;
      setConfirming(false);
      if (isSettingChanged(cause)) {
        try {
          const readBack = await readGeneratedAddress(projectId, deploymentId);
          if (alive.current && readBack) onMoved(readBack);
        } catch {  }
      }
      setError(errorText(cause));
      if (isSignedOutError(cause)) onSignedOut();
    } finally { if (alive.current) setBusy(false); }
  };

  return <>
    <form className="domain-form" onSubmit={(event) => { event.preventDefault(); if (ready && !unobserved) { setError(""); setNotice(""); setConfirming(true); } }}>
      <Field label="Name" help="Letters, digits and hyphens, such as notes. Another app's name, now or before, is refused.">
        <Input value={name} onChange={(event) => { setName(event.target.value); setConfirming(false); setError(""); }} autoCapitalize="none" autoCorrect="off" spellCheck={false} autoComplete="off" placeholder="notes" disabled={disabled || busy || Boolean(unobserved)} />
      </Field>
      <Button type="submit" disabled={disabled || busy || confirming || !ready || Boolean(unobserved)}>Change address</Button>
    </form>
    {error && <p className="domain-error" role="alert" tabIndex={-1} ref={errorRef}>{error}</p>}
    {unobserved && !confirming && <Button disabled={disabled} loading={busy} onClick={() => void move()}>Retry loading</Button>}
    {notice && <p className="domain-notice" role="status">{notice}</p>}
    {confirming && <section className="domain-confirm" aria-label="Confirm address change" tabIndex={-1} ref={confirmationRef}>
      <h4>Move this app to {wanted}?</h4>
      <p>{url} will redirect to the new address, and no other app can take it. People sign in again there. A service that calls the app's HTTP routes needs the new address.</p>
      {usesPasskeys && <p>Passkeys created on the old address do not work on the new one. People with a password sign in with it and add a new passkey. People without one need a reset from Users.</p>}
      {usesGoogle && <p>Add the new address's callback to the app's Google client before you move, or Continue with Google stops working.</p>}
      <div className="domain-actions">
        <Button onClick={() => setConfirming(false)} disabled={busy}>Cancel</Button>
        <Button variant="primary" loading={busy} onClick={() => void move()}>Move address</Button>
      </div>
    </section>}
  </>;
}

type PathConfirmation = { kind: "accept"; change: PathChange; message: string } | { kind: "remove-name" };

function PathAddress({ deploymentId, onSignedOut }: { deploymentId: string; onSignedOut: () => void }) {
  const { state: view, name, setName, signedOut, busy, pending: loading, error, errorRef, save, setError, retry,
    notice, setNotice, noticeRef, confirmation, setConfirmation, confirmationRef } =
    useAddressSetting<"name", PathView, PathConfirmation>(deploymentId, readPath, "name", onSignedOut);

  const apply = (next: PathChange) => {
    if (!view || busy) return;
    setNotice("");
    const notObserved = "The path address does not show the change yet. Reload the editor and check it again.";
    return save(() => setPath(deploymentId, next, { enabled: view.enabled, name: view.name, acceptSharedOrigin: view.acceptSharedOrigin }), {
      prepare(readBack) {
        if (readBack.deploymentId !== deploymentId) throw new Error(notObserved);
        return readBack;
      },
      confirm(readBack) {
        if (readBack.enabled !== next.enabled
          || (next.name !== undefined && readBack.name !== next.name)
          || (next.acceptSharedOrigin !== undefined && readBack.acceptSharedOrigin !== next.acceptSharedOrigin)) {
          throw new Error(notObserved);
        }
        setNotice(next.name === null ? "Name removed. The id address keeps answering." : next.name !== undefined ? "Name saved." : readBack.enabled ? "The path address is on." : "The path address is off. Its name is free for another app.");
      }, handleRefusal(cause) { if (!isSharedOriginRefusal(cause)) return false;
        setConfirmation({ kind: "accept", change: next, message: errorText(cause) });
        return true;
      } });
  };

  const checked = name.trim() ? checkPathName(name) : null;
  const nameError = checked && !checked.ok ? checked.message : "";
  const nameReady = Boolean(checked?.ok && checked.name !== (view?.name ?? ""));

  const saveName = (event: FormEvent) => {
    event.preventDefault();
    if (!checked?.ok || !nameReady) return;
    void apply({ enabled: true, name: checked.name });
  };

  return <section className="domain-step" aria-label="Path address" aria-busy={busy || loading}>
    <h3>Path address</h3>
    {loading && <LoadingBlock label="Reading the path address" rows={2} />}
    {error && <p className="domain-error" role="alert" tabIndex={-1} ref={errorRef}>{error}</p>}
    {!loading && !view && !signedOut && <Button onClick={retry}>Retry loading</Button>}
    {!loading && view && pathNeedsDomain(view) && <p className="domain-notice" role="status">This installation has no path addresses. Whoever runs it can turn them on.</p>}
    {!loading && view && !pathNeedsDomain(view) && <>
      <p>A short link on this installation's own domain, under /p/. It shares that domain with other apps, so keep private data on the app's own address.</p>
      <Switch checked={view.enabled} label="Path address" disabled={busy || signedOut || Boolean(confirmation)} onChange={(enabled) => void apply({ enabled })} />
      {view.enabled && <>
        <dl className="domain-record">
          {view.addresses.map((url, index) => <div key={url}>
            <dt>{pathAddressLabel(index)}</dt>
            <dd><a className="domain-address" href={url} target="_blank" rel="noreferrer">{url}<ExternalLink size={14} /></a><CopyButton label={`Copy ${url}`} value={url} /></dd>
          </div>)}
        </dl>
        <form onSubmit={saveName} className="domain-form">
          <Field label="Name" help={nameError || "3 to 40 letters, digits and hyphens, such as spring-menu. The id address keeps answering."}>
            <Input value={name} aria-invalid={Boolean(nameError) || undefined} onChange={(event) => { setName(event.target.value); setConfirmation(null); setError(""); setNotice(""); }} autoCapitalize="none" autoCorrect="off" spellCheck={false} autoComplete="off" placeholder="spring-menu" disabled={busy || signedOut} />
          </Field>
          <Button type="submit" variant="primary" loading={busy} disabled={signedOut || Boolean(confirmation) || !nameReady}>{view.name ? "Change name" : "Save name"}</Button>
        </form>
        {view.name && <Button variant="danger" disabled={busy || signedOut || Boolean(confirmation)} onClick={() => { setError(""); setConfirmation({ kind: "remove-name" }); }}>Remove name</Button>}
      </>}
    </>}
    {notice && <p className="domain-notice" role="status" tabIndex={-1} ref={noticeRef}>{notice}</p>}
    {confirmation && <section className="domain-confirm" aria-label="Confirm path address" tabIndex={-1} ref={confirmationRef}>
      {confirmation.kind === "accept" ? <>
        <h4>Share this origin?</h4>
        <p>{confirmation.message}</p>
        <div className="domain-actions">
          <Button onClick={() => setConfirmation(null)} disabled={busy}>Cancel</Button>
          <Button variant="primary" loading={busy} onClick={() => void apply({ ...confirmation.change, acceptSharedOrigin: true })}>Accept and turn on</Button>
        </div>
      </> : <>
        <h4>Remove this name?</h4>
        <p>{`/p/${view?.name ?? "name"} stops answering and becomes free for another app. The id address keeps answering.`}</p>
        <div className="domain-actions">
          <Button onClick={() => setConfirmation(null)} disabled={busy}>Cancel</Button>
          <Button variant="danger" loading={busy} onClick={() => void apply({ enabled: true, name: null })}>Remove name</Button>
        </div>
      </>}
    </section>}
  </section>;
}

function CopyButton({ label, value }: { label: string; value: string }) {
  const [feedback, setFeedback] = useState("");
  return <>
    <Button aria-label={label} onClick={async () => {
      try { await navigator.clipboard.writeText(value); setFeedback("Copied"); } catch { setFeedback("Could not copy. Select and copy the value above."); }
    }}>{feedback === "Copied" ? <Check size={14} /> : <Copy size={14} />}Copy</Button>
    {feedback && <small role="status">{feedback}</small>}
  </>;
}

function CopyRecord({ label, value }: { label: string; value: string }) {
  return <div><dt>{label}</dt><dd><code>{value}</code><CopyButton label={`Copy TXT ${label.toLowerCase()}`} value={value} /></dd></div>;
}

function TrafficInstructions({ view }: { view: DomainView }) {
  const target = domainTrafficTarget(view.generatedUrl);
  return <section className="domain-step" aria-label="Traffic and HTTPS setup">
    <h4>2. Connect traffic and HTTPS</h4>
    <Badge tone="neutral">Not checked</Badge>
    {target.local ? <p>This installation runs locally. Public DNS cannot point to localhost. Your hosting provider must supply a public DNS target and an HTTPS certificate.</p> : <>
      <p>For a subdomain, point a CNAME record at <code>{target.hostname}</code>. For a root domain, ask your hosting provider for the required ALIAS or IP records.</p>
      <p>Your hosting provider must configure HTTPS for <code>{view.hostname}</code> and forward requests to this installation.</p>
    </>}
    <p>A verified TXT proves ownership. It does not check traffic routing or the HTTPS certificate.</p>
  </section>;
}
