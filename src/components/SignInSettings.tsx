import { TriangleAlert } from "lucide-react";
import { useEffect, useState } from "react";
import { GOOGLE_CLIENT_ID, GOOGLE_CLIENT_SECRET, listAppUsers, readModules, setGoogleClientPart, setModule, signupModes, type SignInMethod, type SignupMode } from "../deployments/client";
import type { DeploymentVisibility } from "../deployments/manifest";
import { accessEffect, accountChoice, googleClientIdProblem, googleRefusal, methodLabel, redirectUriLabel, signInFacts, signupModeCopy, type GoogleField, type InitialAccess } from "./app-access";
import { observeRequest } from "./access-requests";
import { CopyLine } from "./IntegrationsView";
import { sameJson } from "../lib/same-json";
import { listTitles, neededBy } from "./module-needs";
import { settingsPath } from "./settings-sections";
import { SettingResult } from "./SettingResult";
import { useSettingsDraft, useTextDraft } from "./settings-drafts";
import { Badge, Button, Card, Field, Input, LoadingBlock, Select, Switch, Textarea } from "./ui";
import { useModuleWrite, type PublishedModules } from "./use-published-modules";
import "./app-access.css";

type Published = { shown: boolean; projectId: string; deploymentId: string; visibility: DeploymentVisibility; url: string; modules: PublishedModules };
type Props = Omit<Published, "deploymentId"> & { deploymentId?: string; proposed?: InitialAccess; onDeploy: () => void; onOpenUsers: () => void };

export function SignInSettings({ deploymentId, proposed, onDeploy, onOpenUsers, ...app }: Props) {
  if (!deploymentId) return <Card className="access-card" role="group" aria-label="First deploy">
    <h3>You choose this when you deploy</h3>
    {proposed ? <dl className="settings-facts">
      <div><dt>Who can create an account</dt><dd>{accountChoice(proposed.signInMethods) === "personal" ? "" : `${signupModeCopy[proposed.signupPolicy.mode].label}. `}{accessEffect(app.visibility, proposed.signupPolicy, accountChoice(proposed.signInMethods) === "personal")}</dd></div>
      <div><dt>How people sign in</dt><dd>{methodLabel(proposed.signInMethods)}</dd></div>
    </dl> : <p className="access-note">Nothing in this app needs an account, so the first deploy leaves accounts off.</p>}
    {proposed && <p className="access-note">Deploy starts with these choices and lets you change them. Afterwards they live here.</p>}
    <div className="settings-actions"><Button variant="primary" onClick={onDeploy}>Deploy</Button></div>
  </Card>;
  const { modules } = app;
  const auth = modules.view?.modules.auth;
  if (!auth) return modules.error
    ? <div className="settings-error" role="alert">{modules.error} <Button size="sm" onClick={modules.reload}>Try again</Button></div>
    : <LoadingBlock label="Reading sign-in settings" rows={4} />;
  const published = { ...app, deploymentId };
  const { personal } = signInFacts(auth);
  return <div className="access-view" role="region" aria-label="Sign-in">
    <AccountsSwitch {...published} />
    {auth.state.on && <>
      <SignupPolicyControl {...published} onOpenUsers={onOpenUsers} />
      <Card className="access-card" role="group" aria-label="How people sign in">
        <h3>How people sign in</h3>
        <ul className="feature-list">
          <PasswordMethod personal={personal} />
          <PasskeyMethod {...published} />
          {!personal && <GoogleMethod {...published} />}
        </ul>
      </Card>
      <PasskeysOnly {...published} />
    </>}
  </div>;
}

function useAuthWrite({ deploymentId, modules }: Published, key: string) {
  const write = useModuleWrite(modules, `auth-${key}`, "auth");
  const set = (options: Record<string, unknown> | undefined, on: boolean | undefined, notice: string) => write.run(async (accept) => {
    const view = await setModule(deploymentId, "auth", modules.view!.modules.auth.state, on, options);
    accept(view);
    const saved = view.modules.auth.state;
    if (on !== undefined && saved.on !== on || Object.entries(options ?? {}).some(([name, value]) => !sameJson(saved[name], value))) {
      throw new Error("The live app does not show the change yet. Check the current settings and try again.");
    }
    return notice;
  });
  return { ...write, set };
}

function AccountsSwitch(app: Published) {
  const { error, notice, disabled, set } = useAuthWrite(app, "on");
  const states = app.modules.view!.modules;
  const on = states.auth.state.on;
  const dependents = on ? neededBy("auth", Object.fromEntries(Object.entries(states).map(([name, module]) => [name, module.state]))) : [];
  return <Card className="access-card" role="group" aria-label="App accounts">
    <header className="access-card-head">
      <div><h3>App accounts</h3><p className="access-note">{on ? "People can have an account in this app." : "Nobody can sign in. Everyone sees the same app."}</p></div>
      <Switch label="App accounts" state={on ? "On" : "Off"} checked={on} disabled={disabled || dependents.length > 0} describedBy={dependents.length ? "accounts-needed" : undefined} onChange={(next) => void set(undefined, next, next ? "App accounts are on in the live app." : "App accounts are off in the live app.")} />
    </header>
    {dependents.length > 0 && <p id="accounts-needed" className="feature-needs">{listTitles(dependents)} {dependents.length > 1 ? "need" : "needs"} accounts, so they stay on. {settingsPath("features")} has the switch.</p>}
    <SettingResult error={error} notice={notice} />
  </Card>;
}

type SignupDraft = { mode: SignupMode; entries: string; passkeys: boolean };

function SignupPolicyControl({ onOpenUsers, ...app }: Published & { onOpenUsers: () => void }) {
  const { error, notice, saving, disabled, set, clear } = useAuthWrite(app, "policy");
  const { policy, methods, personal } = signInFacts(app.modules.view!.modules.auth);
  const live: SignupDraft = { mode: policy?.mode ?? "invitation", entries: (policy?.allowlist ?? []).join("\n"), passkeys: policy?.passkeys === true };
  const [draft, setDraft] = useSettingsDraft<SignupDraft>(app.projectId, "sign-in", "policy");
  const { mode, entries } = draft ?? live;
  const passkeys = mode === "open" && (personal || (draft ?? live).passkeys);
  const listOf = (text: string) => [...new Set(text.split(/[\n,]/).map((entry) => entry.trim().toLowerCase()).filter(Boolean))];
  const change = (next: SignupDraft) => {
    const same = next.mode === live.mode && (next.mode !== "allowlist" || next.entries === live.entries) && (next.mode !== "open" || next.passkeys === live.passkeys);
    setDraft(same ? undefined : next);
    clear();
  };
  const save = async () => {
    const saved = await set({
      signupPolicy: { mode, allowlist: mode === "allowlist" ? listOf(entries) : [], ...(passkeys ? { passkeys } : {}) },
      ...(passkeys && !methods.includes("passkey") ? { signInMethods: [...methods, "passkey"] } : {}),
    }, undefined, "Saved. The live app uses it now.");
    if (saved) setDraft(undefined);
  };

  return <Card className="access-card" role="group" aria-label="Who can join">
    <Field label="Who can create an app account" help={accessEffect(app.visibility, { mode, passkeys }, personal)}>
      <Select value={mode} disabled={disabled} onChange={(event) => change({ mode: event.target.value as SignupMode, entries, passkeys })}>
        {signupModes.filter((value) => personal ? value === "open" || value === "invitation" : !signupModeCopy[value].advanced).map((value) => <option key={value} value={value}>{signupModeCopy[value].label}</option>)}
        {!personal && <optgroup label="Advanced">
          {signupModes.filter((value) => signupModeCopy[value].advanced).map((value) => <option key={value} value={value}>{signupModeCopy[value].label}</option>)}
        </optgroup>}
      </Select>
    </Field>
    {mode === "open" && !personal && <div>
      <Switch label="Let people create an account with only a passkey" checked={passkeys} disabled={disabled} describedBy="passkey-signup-help" onChange={(next) => change({ mode, entries, passkeys: next })} />
      <p id="passkey-signup-help" className="access-note">They choose a name and confirm with their fingerprint, face or device PIN. Konae asks for no email, so if they lose every passkey only you can let them back in. After the first such account, passkeys have to stay on.</p>
    </div>}
    {mode === "allowlist" && <Field label="Allowed emails and domains" help="One per line, for example ana@example.com or @example.com. Up to 100 entries. Without verified email, whoever signs up first with a listed address gets it.">
      <Textarea rows={4} value={entries} disabled={disabled} aria-invalid={Boolean(error) || undefined} onChange={(event) => change({ mode, entries: event.target.value, passkeys })} />
    </Field>}
    {mode === "allowlist" && listOf(entries).length === 0 && <p className="access-mail" role="status"><TriangleAlert size={15} /><span>The list is empty, so nobody new can create an account.</span></p>}
    {draft && <div className="settings-actions">
      <Button variant="primary" loading={saving} disabled={disabled} onClick={() => void save()}>Save changes</Button>
      <Button disabled={disabled} onClick={() => setDraft(undefined)}>Discard</Button>
      <span>Not saved yet</span>
    </div>}
    <SettingResult error={error} notice={notice} />
    <p className="access-note">{personal ? "Accounts" : "Accounts and pending invitations"} stay as they are when you change this. {mode === "invitation" && <button type="button" className="link-button" onClick={onOpenUsers}>Invite people</button>}</p>
  </Card>;
}

function PasswordMethod({ personal }: { personal: boolean }) {
  return <li className="feature">
    <header>
      <div><h3>Email and password</h3><p>{personal ? "Off, because this app uses passkeys only." : "Always available while the app has accounts."}</p></div>
      <Badge tone={personal ? "neutral" : "success"}>{personal ? "Off" : "On"}</Badge>
    </header>
  </li>;
}

function PasskeyMethod(app: Published) {
  const { error, notice, disabled, set } = useAuthWrite(app, "passkeys");
  const { methods, policy, personal, passkeyOrigin } = signInFacts(app.modules.view!.modules.auth);
  const signup = policy?.passkeys === true;
  const on = methods.includes("passkey");
  const origin = (passkeyOrigin || app.url).replace(/\/$/, "");
  const next = (allow: boolean): SignInMethod[] => allow ? [...methods, "passkey"] : methods.filter((method) => method !== "passkey");
  return <li className="feature">
    <header>
      <div><h3>Passkeys</h3><p>{personal ? "The only way to sign in to this app." : signup ? "People can create an account and sign in with their fingerprint, face or device PIN." : "People who already have an account can also sign in with their fingerprint, face or device PIN."}</p></div>
      {personal ? <Badge tone="success">On</Badge>
        : <Switch label="Passkeys" state={on ? "On" : "Off"} checked={on} disabled={disabled} onChange={(allow) => void set({ signInMethods: next(allow), ...(signup ? { signupPolicy: { mode: policy!.mode, allowlist: policy!.allowlist } } : {}) }, undefined, "Saved.")} />}
    </header>
    <SettingResult error={error} notice={notice && !personal ? on ? "Passkeys are on in the live app." : "Passkeys are off. People sign in with their password." : ""} />
    {on && <p className="access-note">A passkey works only on the address where the person created it. This app uses {origin}.</p>}
    {on && !personal && <>
      <p className="access-note">People with an email account add their passkey on this page, after confirming their email.</p>
      <CopyLine label="Account settings page" text={`${origin}/_konae/passkeys`} />
    </>}
  </li>;
}

function GoogleMethod(app: Published) {
  const { modules, deploymentId, projectId } = app;
  const { methods, googleClient, redirectUris, notice: warning } = signInFacts(modules.view!.modules.auth);
  const toggle = useAuthWrite(app, "google");
  const client = useModuleWrite(modules, "auth-google-client");
  const [clientId, setClientId] = useTextDraft(projectId, "sign-in", "google-id");
  const [clientSecret, setClientSecret] = useTextDraft(projectId, "sign-in", "google-secret");
  const [refusedField, setRefusedField] = useState<GoogleField>();
  const { clientIdSet, clientSecretSet } = googleClient;
  const ready = clientIdSet && clientSecretSet;
  const on = methods.includes("google");
  const setLabel = (set: boolean) => <Badge tone={set ? "success" : "neutral"}>{set ? "Set" : "Not set"}</Badge>;
  const idProblem = clientId.trim() ? googleClientIdProblem(clientId.trim()) : "";
  const refusal = client.cause ? googleRefusal(client.cause, refusedField) : null;

  const saveClient = () => client.run(async (accept) => {
    if (clientId.trim()) {
      setRefusedField("clientId");
      await setGoogleClientPart(projectId, GOOGLE_CLIENT_ID, clientId.trim());
      setClientId("");
    }
    if (clientSecret.trim()) {
      setRefusedField("clientSecret");
      await setGoogleClientPart(projectId, GOOGLE_CLIENT_SECRET, clientSecret.trim());
      setClientSecret("");
    }
    setRefusedField(undefined);
    accept(await readModules(deploymentId));
    return "Saved. Konae keeps the values and never shows them again.";
  });
  const methodsWith = (google: boolean): SignInMethod[] => (["password", "google", "passkey"] as const).filter((method) => method === "google" ? google : methods.includes(method));

  return <li className="feature" role="group" aria-label="Sign in with Google">
    <header>
      <div><h3>Google</h3><p>People can also sign in with their Google account.</p></div>
      <Switch label="Continue with Google" state={on ? "On" : "Off"} checked={on} disabled={toggle.disabled || (!ready && !on)} describedBy={!ready && !on ? "google-needs-client" : undefined}
        onChange={(next) => void toggle.set({ signInMethods: methodsWith(next) }, undefined, next ? "Google is on. The sign-in page shows Continue with Google now." : "Google is off. Other sign-in methods are unchanged.")} />
    </header>
    {!ready && !on && <p id="google-needs-client" className="feature-needs">Needs a Google client ID and secret. Follow the steps below.</p>}
    {warning && on && !ready && <p className="access-mail" role="status"><TriangleAlert size={15} /><span>{warning}</span></p>}
    <SettingResult error={toggle.error} notice={toggle.notice} />
    <details>
      <summary>{ready ? "Change the Google client" : "Set up Google"}</summary>
      <ol className="access-steps">
        <li>
          <strong>Make a Google client for this app.</strong>
          <p className="access-note">In the Google Cloud console, open APIs &amp; Services, then Credentials, and create an OAuth client ID of type Web application. Paste {redirectUris.length > 1 ? "each address" : "this address"} under Authorized redirect URIs.</p>
          {redirectUris.map((uri, index) => <CopyLine key={uri} label={redirectUriLabel(uri, index)} text={uri} />)}
        </li>
        <li>
          <strong>Paste the client ID and secret Google shows you.</strong>
          <div className="access-form-row">
            <Field label="Client ID" help={idProblem || (clientIdSet ? "Set. Paste a new one to replace it." : "Ends with .apps.googleusercontent.com")}>
              <Input value={clientId} aria-invalid={Boolean(idProblem) || refusal?.field === "clientId" || undefined} autoComplete="off" spellCheck={false} onChange={(event) => setClientId(event.target.value)} />
            </Field>
            <Field label="Client secret" help={clientSecretSet ? "Set. Paste a new one to replace it." : "Starts with GOCSPX- for a new client"}>
              <Input type="password" value={clientSecret} aria-invalid={refusal?.field === "clientSecret" || undefined} autoComplete="off" onChange={(event) => setClientSecret(event.target.value)} />
            </Field>
          </div>
          <div className="access-actions">
            <span>Client ID {setLabel(clientIdSet)} Client secret {setLabel(clientSecretSet)}</span>
            <Button variant="primary" size="sm" loading={client.saving} disabled={client.disabled || Boolean(idProblem) || (!clientId.trim() && !clientSecret.trim())} onClick={() => void saveClient()}>Save client</Button>
          </div>
          <SettingResult error={refusal?.message ?? client.error} notice={client.notice} />
        </li>
        <li><strong>Turn on Google above.</strong></li>
      </ol>
      <p className="access-note">A person who continues with Google reaches the app account with the same email. Google proves only Gmail addresses and addresses of a Google Workspace domain, so anyone else signs in with email and password. Who can create an account stays as you chose above.</p>
    </details>
  </li>;
}

function PasskeysOnly(app: Published) {
  const { error, notice, saving, disabled, set } = useAuthWrite(app, "personal");
  const [occupied, setOccupied] = useState(false);
  const [, setPolicyDraft] = useSettingsDraft<SignupDraft>(app.projectId, "sign-in", "policy");
  const { deploymentId, modules, shown } = app;
  useEffect(() => shown ? observeRequest(listAppUsers(deploymentId, { limit: 1 }), ({ users }) => setOccupied(users.length > 0), () => setOccupied(false)) : undefined, [deploymentId, modules.view, shown]);
  const { personal, policy } = signInFacts(app.modules.view!.modules.auth);
  const signup = policy?.passkeys === true;
  const withoutSignup = { mode: policy?.mode ?? "invitation", allowlist: policy?.allowlist ?? [] };
  return <Card className="access-card" role="group" aria-label="Passkeys only">
    <h3>{personal ? "Go back to email and password" : "Use passkeys only"}</h3>
    <p className="access-note">{personal
      ? "People then sign in with an email and a password. You can change this only before the app has its first account, because an account without email always needs passkeys."
      : (signup ? "People create their account with a passkey, without email or password. This turns off Google." : "Only people you invite get an account, and they sign in with a passkey. This turns off Google.") + " You can change it only while the app has no accounts and no pending invitations, on its own HTTPS address or a localhost subdomain."}</p>
    <div className="settings-actions"><Button loading={saving} disabled={disabled || occupied} aria-describedby={occupied ? "personal-occupied" : undefined} onClick={async () => { if (await (personal
      ? set({ signInMethods: ["password"], ...(signup ? { signupPolicy: withoutSignup } : {}) }, undefined, "People now sign in with email and password.")
      : set({ signInMethods: ["passkey"], signupPolicy: signup ? policy : { mode: "invitation", allowlist: [] } }, undefined, "Passkeys are now the only way to sign in."))) setPolicyDraft(undefined); }}>{personal ? "Use email and password" : "Use passkeys only"}</Button>{occupied && <span id="personal-occupied">Off, because this app already has accounts.</span>}</div>
    <SettingResult error={error} notice={notice} />
  </Card>;
}
