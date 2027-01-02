import { visibilityAfterDeploy } from "../deployments/manifest";
import { message, observeRequest } from "./access-requests";
import { ExternalLink, KeyRound, Rocket, Send } from "lucide-react";
import { Loader2 } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import { createAppInvitations, listAppInvitations, listAppUsers, listSecrets, readContactEmail, readMailStatus, readPublishedAccess, type ContactEmailState, type DeploymentReceipt, type MailStatus, type SignupMode } from "../deployments/client";
import { templateAccess } from "./template-access";
import { PersonalEnrollment } from "./PersonalEnrollment";
import { missingContactSentence } from "./AppContactEmail";
import { readDomain } from "../deployments/domains";
import type { DeploymentVisibility } from "../deployments/manifest";
import { actionSentence, actionTitle, deployReadiness, modulesOff, ownerFixes, undeclaredCalls, type ReleaseFacts } from "./action-readiness";
import { hintOf, refusalCodes, type RefusalCode } from "../kernel/refusal";
import type { MiniAppProject } from "../lib/types";
import type { OwnerSession } from "./owner-session";
import { accessEffect, accountChoice, firstPublishAccess, type AccountChoice, type FirstAccessChoice, type InitialAccess, firstPublishModes, mailReadiness, methodLabel, republishAccessNote, selfInviteOutcome, signupModeCopy, visibilityCopy } from "./app-access";
import { CopyLine } from "./IntegrationsView";
import { listTitles } from "./module-needs";
import type { SettingsSection } from "./settings-sections";
import { Alert, Button, Dialog, Radio, Select } from "./ui";
import "./app-access.css";

type Props = {
  managedBuild?: { artifactDigest: string | undefined; onOpenBuilds: () => void };
  project: MiniAppProject;
  access: FirstAccessChoice;
  onAccess: (choice: FirstAccessChoice) => void;
  deployment: DeploymentReceipt | null;
  publishing: boolean;
  awaitingReadback?: boolean;
  error: string;
  errorCode?: string;
  session: OwnerSession;
  signInHref: string;
  onClose: () => void;
  current?: DeploymentReceipt | null;
  onDeploy: (visibility: DeploymentVisibility, access?: InitialAccess) => void;
  onReadback: () => void;
  onObserved: (live: DeploymentReceipt) => void;
  onSignedOut: () => void;
  onTestAccounts: () => void;
  onEditAuth: () => void;
  onOpenUsers?: () => void;
  isFormTemplate?: boolean;
  onOpenIntegrations?: () => void;
  onOpenContactEmail?: () => void;
  onOpenActions?: () => void;
  onOpenSettings?: (section: SettingsSection) => void;
  unchanged?: boolean | null;
  ownerEmail?: string | null;
};

function republishSentence(unchanged: boolean | null) {
  if (unchanged === true) return "The published files match this draft. Publishing again keeps the app's accounts and rows.";
  if (unchanged === false) return "Deploy replaces the published version with this draft. The app keeps its accounts and rows.";
  return "This publishes what the editor holds now. The app keeps its accounts and rows.";
}

type PublishedAccess = Awaited<ReturnType<typeof readPublishedAccess>>;
type PolicyRead = { status: "loading" } | { status: "ready"; value: PublishedAccess } | { status: "unknown"; reason: string };

function usePublishedPolicy(deploymentId?: string, onObserved?: Props["onObserved"]) {
  const [policy, setPolicy] = useState<PolicyRead>({ status: "loading" });
  const [revision, retry] = useState(0);
  const observed = useRef(onObserved);
  observed.current = onObserved;
  useEffect(() => {
    if (!deploymentId) return;
    setPolicy({ status: "loading" });
    return observeRequest(readPublishedAccess(deploymentId), (value) => {
      observed.current?.(value.deployment);
      setPolicy({ status: "ready", value });
    }, (cause) => setPolicy({ status: "unknown", reason: message(cause) }));
  }, [deploymentId, revision]);
  const notice = policy.status === "unknown"
    ? <Alert tone="warning" action={<Button size="sm" onClick={() => retry((n) => n + 1)}>Check again</Button>}>Could not check live access. {policy.reason}</Alert>
    : policy.status === "loading" ? <span className="publish-reading" role="status">Checking live access…</span> : null;
  return { live: policy.status === "ready" ? policy.value : null, notice };
}

function useReleaseFacts(projectId: string, deploymentId: string | undefined, signedIn: boolean): ReleaseFacts {
  const [secrets, setSecrets] = useState<ReleaseFacts["secrets"]>();
  const [rules, setRules] = useState<ReleaseFacts["rules"]>();
  useEffect(() => {
    if (!signedIn) return;
    let live = true;
    listSecrets(projectId).then((answer) => {
      if (live) setSecrets(answer.secrets);
    }, () => undefined);
    return () => { live = false; };
  }, [projectId, signedIn]);
  useEffect(() => {
    if (!signedIn || !deploymentId) return;
    let live = true;
    readDomain(deploymentId).then((view) => { if (live && view.rules) setRules(view.rules); }, () => undefined);
    return () => { live = false; };
  }, [deploymentId, signedIn]);
  return { secrets, rules };
}

function setsSecret(code: string | undefined): boolean {
  return code !== undefined && refusalCodes().includes(code as RefusalCode) && hintOf(code as RefusalCode).tool === "secret_set";
}

export function DeployDialog({ managedBuild, access, onAccess, project, deployment, publishing, awaitingReadback = false, error, errorCode, session, signInHref, onClose, onDeploy, onReadback, onObserved, onSignedOut, onTestAccounts, onEditAuth, current = null, onOpenUsers, isFormTemplate, onOpenIntegrations, onOpenContactEmail, onOpenSettings, onOpenActions, unchanged = null, ownerEmail }: Props) {
  const republish = Boolean(current);
  const visibility = republish || managedBuild ? visibilityAfterDeploy(current?.manifest.visibility, project.manifest.visibility) : access.visibility;
  const initial = republish ? undefined : firstPublishAccess(project, visibility, access);
  const signupMode = initial?.signupPolicy.mode;
  const method = initial && accountChoice(initial.signInMethods);
  const personal = method === "personal";
  const { live, notice } = usePublishedPolicy(republish && !deployment ? current?.id : undefined, onObserved);
  const incompatible = !republish && visibility === "public" && personal && !initial?.signupPolicy.passkeys;
  const chooseVisibility = (next: DeploymentVisibility) => onAccess({ visibility: next });
  const owner = ownerEmail || (session.state === "signed-in" ? session.ownerId : null);
  const signedOut = session.state === "signed-out";
  const facts = useReleaseFacts(project.id, current?.id, session.state === "signed-in");
  const { refusal, ownerActs, actions } = deployReadiness(project, facts);
  const paused = republish && current?.maintenance === true;
  const off = republish && live ? modulesOff(project.files, live.modules) : [];
  const undeclared = refusal ? [] : undeclaredCalls(project.files, actions);
  const errorRef = useRef<HTMLDivElement>(null);
  const signupPolicyId = useId();
  const address = current?.url.replace(/^https?:\/\//, "").replace(/\/$/, "");

  useEffect(() => {
    if (error && !publishing) errorRef.current?.focus();
  }, [error, publishing]);

  const rules = templateAccess(project.files, visibility);
  const deployLabel = republish ? unchanged ? "Deploy again" : "Deploy changes" : `Deploy ${visibility}`;

  return (
    <Dialog
      title={deployment ? `${project.name} is published` : `Deploy ${project.name}`}
      description={deployment ? undefined : republish ? republishSentence(unchanged) : "Deploy this app so people can open it at its own address."}
      onClose={onClose}
      className={`deploy-dialog${refusal ? " is-refused" : ""}`}
      footer={deployment ? undefined : <>
        {signedOut && <p className="publish-footnote"><KeyRound size={13} aria-hidden="true" /> Sign in as the owner to deploy. You come back to this app.</p>}
        <Button onClick={onClose}>Cancel</Button>
        {awaitingReadback ? null : signedOut ? (
          <a className="ui-button ui-button-md ui-button-primary deploy-confirm" href={signInHref}><KeyRound size={14} /> Sign in to deploy</a>
        ) : (
          <Button
            variant="primary"
            className="deploy-confirm"
            disabled={refusal !== null || paused || off.length > 0 || incompatible || republish && !live || Boolean(managedBuild && !managedBuild.artifactDigest)}
            aria-disabled={publishing || undefined}
            aria-busy={publishing || undefined}
            onClick={() => { if (!publishing && !refusal) onDeploy(visibility, republish || managedBuild ? undefined : initial); }}
          >
            {publishing ? <><Loader2 className="spin" size={14} /> Deploying…</> : <><Rocket size={14} /> {deployLabel}</>}
          </Button>
        )}
      </>}
    >
      {deployment ? (
        <>
          <PublishedState owner={owner} isFormTemplate={isFormTemplate} onObserved={onObserved} onSignedOut={onSignedOut} deployment={deployment} ownerEmail={ownerEmail} busy={publishing} onClose={onClose} onOpenUsers={onOpenUsers} onOpenContactEmail={onOpenContactEmail} />
          {awaitingReadback && error && <div className="ui-dialog-body" ref={errorRef} tabIndex={-1}><Alert tone="danger" action={<Button disabled={publishing} onClick={onReadback}>Check again</Button>}>{error}</Alert></div>}
        </>
      ) : (
        <div className="ui-dialog-body publish-body">
          {owner && <p className="publish-note">Konae account · {owner}</p>}
          {republish && notice}
          {incompatible && <Alert tone="warning">This app uses passkeys only. Keep it private or change its account settings first.</Alert>}
          {managedBuild && (managedBuild.artifactDigest
            ? <p className="publish-note">Reviewed artifact <code style={{ overflowWrap: "anywhere" }}>{managedBuild.artifactDigest}</code></p>
            : <Alert tone="warning" action={<Button size="sm" onClick={managedBuild.onOpenBuilds}>Build console</Button>}>Build the current candidate and open its review before publishing.</Alert>)}
          {undeclared.length > 0 && <Alert tone="warning" title="Part of the app will not work" action={onOpenActions && <Button size="sm" onClick={onOpenActions}>Open actions.json</Button>}>
            The page calls {undeclared.join(", ")}, and actions.json does not declare {undeclared.length === 1 ? "it" : "them"}.
          </Alert>}
          {paused && <Alert tone="danger" title="This app is in maintenance" action={onOpenSettings && <Button size="sm" onClick={() => onOpenSettings("general")}>Open General</Button>}>
            Konae refuses the deploy until you take the app out of maintenance.
          </Alert>}
          {off.length > 0 && <Alert tone="danger" title={`${listTitles(off)} ${off.length === 1 ? "is" : "are"} off`} action={onOpenSettings && (off[0] === "auth" ? <Button size="sm" onClick={() => onOpenSettings("users")}>Open Users</Button> : <Button size="sm" onClick={() => onOpenSettings("features")}>Open Features</Button>)}>
            This version uses {off.length === 1 ? "it" : "them"}, so Konae refuses the deploy until you turn {off.length === 1 ? "it" : "them"} on.
          </Alert>}
          {refusal ? (
            <Alert tone="danger" title="Deploy is refused" action={ownerActs
              ? onOpenIntegrations && <Button size="sm" onClick={onOpenIntegrations}>Open Connections</Button>
              : onOpenActions && <Button size="sm" onClick={onOpenActions}>Open actions.json</Button>}>
              {refusal}
            </Alert>
          ) : (
            <>
              <dl className="publish-facts">
                <div>
                  <dt>Who can open the app?</dt>
                  <dd>
                    {republish || managedBuild
                      ? <>{live && live.deployment.manifest.visibility !== visibility && <strong>Live now · {live.deployment.manifest.visibility}. On deploy · </strong>}{visibilityCopy[visibility].label}. {visibilityCopy[visibility].sentence}</>
                      : (
                        <div className="publish-visibility" role="radiogroup" aria-label="Deployment visibility">
                          <Radio name="deployment-visibility" value="public" checked={visibility === "public"} onChange={() => chooseVisibility("public")} label={<><strong>Public</strong> <span>Anyone with the link</span></>} />
                          <Radio name="deployment-visibility" value="private" checked={visibility === "private"} onChange={() => chooseVisibility("private")} label={<><strong>Private</strong> <span>Only people with an app account</span></>} />
                        </div>
                      )}
                  </dd>
                </div>
                {republish && live && <div>
                  <dt>Live accounts</dt>
                  <dd>{!live.enabled ? "App accounts are off." : <>
                    {methodLabel(live.methods)}. {live.mode && accessEffect(live.deployment.manifest.visibility, { mode: live.mode, passkeys: live.passkeySignup }, accountChoice(live.methods) === "personal")}
                  </>}</dd>
                </div>}
                {managedBuild && initial && <div>
                  <dt>Reviewed settings</dt>
                  <dd>{methodLabel(initial.signInMethods)}. {accessEffect(visibility, initial.signupPolicy, personal)}</dd>
                </div>}
                {!republish && !managedBuild && initial && signupMode && <>
                  {!personal && <div>
                    <dt><label htmlFor={signupPolicyId}>Who can create an app account</label></dt>
                    <dd>
                      <Select id={signupPolicyId} aria-describedby={`${signupPolicyId}-help`} value={signupMode} onChange={(event) => onAccess({ ...access, mode: event.target.value as SignupMode })}>
                        {firstPublishModes.map((mode) => <option key={mode} value={mode}>{signupModeCopy[mode].label}</option>)}
                        {firstPublishAccess(project, visibility)?.signupPolicy.mode === "allowlist" && <option value="allowlist">Allowlist</option>}
                      </Select>
                      <p id={`${signupPolicyId}-help`} className="publish-note">{accessEffect(visibility, initial.signupPolicy, false)}</p>
                    </dd>
                  </div>}
                  <div>
                    <dt><label htmlFor={`${signupPolicyId}-method`}>How people sign in</label></dt>
                    <dd>
                      <Select id={`${signupPolicyId}-method`} value={method} onChange={(event) => onAccess({ ...access, choice: event.target.value as AccountChoice })}>
                        <option value="email">Email and password</option>
                        <option value="optional">Email and password with optional passkeys</option>
                        {(visibility === "private" || personal) && <option value="personal">Passkeys only · email optional</option>}
                      </Select>
                      {initial.signInMethods.includes("google") && <p className="publish-note">Google sign-in stays enabled.</p>}
                      {personal && <p className="publish-note">{accessEffect(visibility, initial.signupPolicy, true)} To reset lost passkeys, confirm your Konae password or sign in to Konae again.</p>}
                      {method === "optional" && <p className="publish-note">You can share a QR code or link for the first passkey. People who already sign in can add a passkey to their account.</p>}
                      {method !== "email" && <p className="publish-note">Passkeys need a dedicated HTTPS address or a localhost subdomain.</p>}
                    </dd>
                  </div>
                </>}
                {!republish && !initial && <div><dt>App accounts</dt><dd>Off. Visitors can use this page without signing in.</dd></div>}
                <div>
                  <dt>Address</dt>
                  <dd>{current && address
                    ? <a className="publish-address" href={current.url} target="_blank" rel="noreferrer">{address}<ExternalLink size={12} aria-hidden="true" /></a>
                    : "Shown after the first deploy."}</dd>
                </div>
              </dl>
              {republish && live && live.deployment.manifest.visibility !== visibility && <p className="publish-note">{republishAccessNote({ visibility: live.deployment.manifest.visibility, mode: live.mode }, visibility)}</p>}
              {actions.length > 0 && (
                <section className="publish-can-do" aria-label="What the app lets people do">
                  <h3>What people can do</h3>
                  {rules && <p className="receipt-policy">{rules}</p>}
                  <ul>
                    {actions.map((action) => (
                      <li key={action.name}><strong>{actionTitle(action.name)}</strong> <span>{actionSentence(action, visibility)}</span></li>
                    ))}
                  </ul>
                  <p className="publish-note">{!rules && "We haven't checked which rows another account can see. "}<button type="button" className="link-button" onClick={onTestAccounts}>Test with two accounts</button></p>
                </section>
              )}
              {(republish || managedBuild) && <button type="button" className="link-button" onClick={onEditAuth}>Change access</button>}
            </>
          )}

          {error && (
            <div className="publish-failure" tabIndex={-1} ref={errorRef}>
              <Alert tone="danger" title={awaitingReadback ? "Checking deployment" : "Deployment failed"} action={awaitingReadback ? <Button disabled={publishing} onClick={onReadback}>Check again</Button> : onOpenIntegrations && ownerFixes(errorCode) && setsSecret(errorCode) ? <Button size="sm" onClick={onOpenIntegrations}>Set it in Connections</Button> : signedOut ? <a className="ui-button ui-button-sm ui-button-secondary" href={signInHref}>Sign in to deploy</a> : undefined}>{error}</Alert>
            </div>
          )}
        </div>
      )}
    </Dialog>
  );
}

function useFirstAccount(deploymentId: string, enabled: boolean, readMail: boolean) {
  const [revision, retry] = useState(0);
  const [state, setState] = useState<{ noAccounts: boolean; noActive: boolean; mail: MailStatus | null } | null>(null);
  const [error, setError] = useState("");
  useEffect(() => {
    if (!enabled) return;
    setError("");
    setState(null);
    return observeRequest(Promise.all([
      listAppUsers(deploymentId, { limit: 1 }),
      listAppUsers(deploymentId, { limit: 1, state: "active" }),
      readMail ? readMailStatus() : null,
    ]), ([page, active, mail]) => {
      setState({ noAccounts: page.users.length === 0, noActive: active.users.length === 0, mail });
    }, (cause) => setError(message(cause)));
  }, [deploymentId, enabled, readMail, revision]);
  return { state, error, reload: () => retry((n) => n + 1) };
}

type SelfInvite = { status: "idle" } | { status: "sending"; key: string } | { status: "sent"; text: string; link?: string } | { status: "failed"; key: string; text: string };

type ReceiptProps = Pick<Props, "isFormTemplate" | "onObserved" | "onClose" | "onOpenUsers" | "onOpenContactEmail" | "ownerEmail" | "onSignedOut"> & {
  deployment: DeploymentReceipt;
  owner: string | null;
  busy: boolean;
};

function PublishedState({ deployment, owner, isFormTemplate, onObserved, ownerEmail, busy, onClose, onOpenUsers, onOpenContactEmail, onSignedOut }: ReceiptProps) {
  const { live, notice } = usePublishedPolicy(deployment.id, onObserved);
  const current = live?.deployment ?? deployment;
  const isPrivate = current.manifest.visibility === "private";
  const personal = live?.enabled && accountChoice(live.methods) === "personal";
  const canInviteByEmail = !personal && !!ownerEmail?.includes("@") && live?.mode !== "allowlist";
  const [copied, setCopied] = useState("");
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(current.url);
      setCopied("Address copied. Everyone still follows the app's access rules.");
    } catch { setCopied("Select the address above to copy it."); }
  };
  const [contact, setContact] = useState<ContactEmailState | null>(null);
  useEffect(() => observeRequest(readContactEmail(deployment.id), setContact, () => {}), [deployment.id]);
  const missingContact = missingContactSentence(contact);
  const { state: first, error, reload } = useFirstAccount(deployment.id, isPrivate && !!live?.enabled, canInviteByEmail);
  const [invite, setInvite] = useState<SelfInvite>({ status: "idle" });
  const offerSelfInvite = Boolean(canInviteByEmail && first?.noAccounts && invite.status !== "sent");
  const mail = mailReadiness(first?.mail ?? null);
  const openRef = useRef<HTMLAnchorElement>(null);
  const inviteRef = useRef<HTMLButtonElement>(null);
  const resultRef = useRef<HTMLParagraphElement>(null);
  const mailReasonId = useId();
  useEffect(() => { openRef.current?.focus(); }, []);
  useEffect(() => {
    if (offerSelfInvite && document.activeElement === openRef.current) inviteRef.current?.focus();
  }, [offerSelfInvite]);
  useEffect(() => { if (invite.status === "sent") resultRef.current?.focus(); }, [invite.status]);

  const inviteSelf = async () => {
    if (!ownerEmail || invite.status === "sending" || !mail.ready) return;
    const key = invite.status === "failed" ? invite.key : `self-${crypto.randomUUID()}`;
    setInvite({ status: "sending", key });
    try {
      const answer = await createAppInvitations(deployment.id, [ownerEmail], key);
      const result = answer.results[0];
      const created = result && (result.status === "invited" || result.status === "already-invited") && result.acceptable;
      const listed = created ? (await listAppInvitations(deployment.id, { limit: 25 })).invitations.find((row) => row.email.toLowerCase() === ownerEmail.toLowerCase() && row.status === "pending") : undefined;
      const outcome = selfInviteOutcome(result, listed, ownerEmail);
      setInvite(outcome.sent ? { status: "sent", text: outcome.text, link: outcome.link } : { status: "failed", key, text: outcome.text });
    } catch (cause) {
      setInvite({ status: "failed", key, text: cause instanceof Error ? cause.message : String(cause) });
    }
  };

  const devMailbox = first?.mail?.transport === "development"
    ? " This installation writes email to mailbox.jsonl in its data folder instead of sending it." : "";

  return <div className="ui-dialog-body deploy-receipt">
    {owner && <p className="publish-note">Konae account · {owner}</p>}
    <a className="published-url" href={current.url} target="_blank" rel="noreferrer"><span>{current.url}</span><ExternalLink size={14} aria-hidden="true" /></a>
    {notice}
    {live && <p className="receipt-policy">{isPrivate ? "Private. People sign in before the app loads." : "Public. Anyone with the link can open it."}{" "}
      {!live.enabled ? "App accounts are off." : <>
        {personal ? `Passkeys only. ${live.passkeySignup ? "Anyone can create an account with a name and a passkey." : "You choose who can join."}` : <>
          {live.mode && `New app accounts: ${signupModeCopy[live.mode].label}. `}{methodLabel(live.methods)}.
        </>}
      </>}
    </p>}
    {error && <Alert tone="warning" action={<Button onClick={reload}>Check again</Button>}>Could not check the app's accounts. {error}</Alert>}
    {first?.noAccounts && invite.status !== "sent" && <p className="receipt-self-invite">
      {live?.mode === "open" ? "No accounts yet. Anyone can sign up and enter." : "Nobody can enter yet."}
      {offerSelfInvite && ` Invite yourself at ${ownerEmail} to join.`}
    </p>}
    {first?.noActive && !first.noAccounts && <p className="receipt-self-invite">
      No active accounts yet. {personal ? "Open Manage users to replace a pending link or resume an account." : "Check pending and suspended accounts in Settings > Access > Users."}
    </p>}
    {first?.noAccounts && personal && <PersonalEnrollment deploymentId={deployment.id} onChanged={reload} onSignedOut={onSignedOut} />}
    {live?.enabled && isFormTemplate && onOpenUsers && <p className="publish-note">
      Reading the messages needs an app account{live.mode === "invitation" ? ", so invite whoever answers them" : ""}. Then give that account access to the inbox. Email notifications do not grant it.{" "}
      <button type="button" className="link-button" onClick={onOpenUsers}>Choose who reads the inbox</button>
    </p>}
    {copied && <p role="status" className="publish-note">{copied}</p>}
    {invite.status === "sent" && <p className="receipt-self-invite" role="status" tabIndex={-1} ref={resultRef}>{invite.text}{!invite.link && devMailbox}</p>}
    {invite.status === "sent" && invite.link && <CopyLine label="Invitation link" text={invite.link} />}
    {invite.status === "failed" && <p className="deploy-contact-missing" role="alert">{invite.text}</p>}
    {offerSelfInvite && !mail.ready && <p id={mailReasonId} className="publish-note">{mail.reason}</p>}
    {missingContact && <p className="deploy-contact-missing" role="status">{missingContact}{onOpenContactEmail && <> <button type="button" className="link-button" onClick={onOpenContactEmail}>Set a contact email</button></>}</p>}
    <div className="receipt-actions">
      {offerSelfInvite && <Button ref={inviteRef} variant="primary" disabled={!mail.ready} aria-busy={invite.status === "sending" || undefined} aria-describedby={mail.ready ? undefined : mailReasonId} onClick={() => void inviteSelf()}>{invite.status === "sending" ? <><Loader2 className="spin" size={14} aria-hidden="true" /> Inviting…</> : <><Send size={14} aria-hidden="true" /> Invite yourself</>}</Button>}
      {invite.status === "sent" && invite.link && <a className="ui-button ui-button-md ui-button-primary" href={invite.link} target="_blank" rel="noreferrer"><ExternalLink size={14} aria-hidden="true" /> Open the invitation</a>}
      <a ref={openRef} className={`ui-button ui-button-md ${offerSelfInvite || invite.status === "sent" && invite.link ? "ui-button-secondary" : "ui-button-primary"} published-open`} href={current.url} target="_blank" rel="noreferrer"><ExternalLink size={14} aria-hidden="true" /> {personal ? "Sign in" : "Open the app"}</a>
      <Button onClick={() => void copy()}>Copy address</Button>
      {live?.enabled && onOpenUsers && <Button onClick={onOpenUsers}>{live.mode === "invitation" && !personal ? "Invite people" : "Manage users"}</Button>}
      <Button onClick={onClose} disabled={busy} aria-busy={busy || undefined}>Done</Button>
    </div>
  </div>;
}
