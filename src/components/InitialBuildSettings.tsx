import type { DeploymentVisibility } from "../deployments/manifest";
import type { CandidateProject } from "../deployments/source-digest-identity";
import { signupModes, type SignupMode } from "../deployments/client";
import { accountChoice, accessEffect, firstPublishAccess, firstPublishModes, signupModeCopy, type AccountChoice } from "./app-access";
import { Field, Select, Switch } from "./ui";

type Props = {
  project: CandidateProject;
  onChange: (selection: Pick<CandidateProject, "manifest" | "initialSettings">) => void;
};

export function InitialBuildSettings({ project, onChange }: Props) {
  const { manifest, initialSettings } = project;
  const access = firstPublishAccess(project, manifest.visibility, { managed: true });
  const choice = access && accountChoice(access.signInMethods);
  const personal = choice === "personal";
  const functions = initialSettings?.modules?.functions ?? project.modules?.functions;

  function changeVisibility(visibility: DeploymentVisibility) {
    onChange({ manifest: { ...manifest, visibility }, initialSettings });
  }
  function changeAccess(options: { mode?: SignupMode; choice?: AccountChoice }) {
    const next = firstPublishAccess(project, manifest.visibility, { ...options, managed: true });
    if (!next) return;
    const modules = { ...project.modules, ...initialSettings?.modules };
    modules.auth = { ...modules.auth, on: true };
    onChange({ manifest, initialSettings: { ...initialSettings, ...next, modules } });
  }
  function changeFunctions(on: boolean) {
    const modules = { ...project.modules, ...initialSettings?.modules, functions: { ...functions, on } };
    onChange({ manifest, initialSettings: { ...initialSettings, modules } });
  }

  return (
    <details className="build-console-notices">
      <summary>First deployment settings</summary>
      <Field label="Who can open it">
        <Select value={manifest.visibility} onChange={(event) => changeVisibility(event.currentTarget.value === "public" ? "public" : "private")}>
          <option value="private">People with an app account</option>
          <option value="public" disabled={personal}>Anyone with the link</option>
        </Select>
      </Field>
      {access && <>
        {!personal && <Field label="Who can create an app account">
          <Select value={access.signupPolicy.mode} onChange={(event) => {
            const mode = signupModes.find(item => item === event.currentTarget.value);
            if (mode) changeAccess({ mode });
          }}>
            {firstPublishModes.map((item) => <option key={item} value={item}>{signupModeCopy[item].label}</option>)}
            {access.signupPolicy.mode === "allowlist" && <option value="allowlist">Allowlist</option>}
          </Select>
        </Field>}
        <Field label="How people sign in" help={accessEffect(manifest.visibility, access.signupPolicy.mode, personal)}>
          <Select value={choice} onChange={(event) => changeAccess({ choice: event.target.value as AccountChoice })}>
            <option value="email">Email and password</option>
            <option value="optional">Email and password with optional passkeys</option>
            {(manifest.visibility === "private" || personal) && <option value="personal">Passkeys only · invite without email</option>}
          </Select>
        </Field>
        {access.signInMethods.includes("google") && <p>Google sign-in stays enabled.</p>}
        {personal && <p>To reset lost passkeys, confirm your Konae password or sign in again with Clerk.</p>}
        {choice !== "email" && <p>Passkeys need a dedicated HTTPS address or a localhost subdomain.</p>}
      </>}
      {Object.hasOwn(project.files, "functions.json") && <Switch checked={functions?.on === true} onChange={changeFunctions} label="Enable Functions in this build" />}
    </details>
  );
}
