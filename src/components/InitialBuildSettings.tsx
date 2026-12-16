import type { DeploymentVisibility } from "../deployments/manifest";
import type { CandidateProject } from "../deployments/source-digest-identity";
import { signupModes, type SignupMode } from "../deployments/client";
import { defaultSignupMode, firstPublishModes, signupModeCopy } from "./app-access";
import { Field, Select, Switch } from "./ui";

type Props = {
  project: CandidateProject;
  onChange: (selection: Pick<CandidateProject, "manifest" | "initialSettings">) => void;
};

export function InitialBuildSettings({ project, onChange }: Props) {
  const { manifest, initialSettings } = project;
  const passkeys = initialSettings?.signInMethods?.includes("passkey") === true;
  const keysOnly = passkeys && initialSettings?.signInMethods?.length === 1;
  const mode = initialSettings?.signupPolicy?.mode;
  const signupMode = mode ?? defaultSignupMode(manifest.visibility);
  const functions = initialSettings?.modules?.functions ?? project.modules?.functions;

  function changeVisibility(visibility: DeploymentVisibility) {
    onChange({ manifest: { ...manifest, visibility }, initialSettings });
  }
  function changeSignup(mode: SignupMode) {
    onChange({ manifest, initialSettings: { ...initialSettings, signupPolicy: { mode, allowlist: [] } } });
  }
  function changeFunctions(on: boolean) {
    const modules = { ...project.modules, ...initialSettings?.modules, functions: { ...functions, on } };
    onChange({ manifest, initialSettings: { ...initialSettings, modules } });
  }

  return (
    <details className="build-console-notices">
      <summary>First deployment settings</summary>
      <Field label="Who can open it">
        <Select disabled={passkeys} value={manifest.visibility} onChange={(event) => changeVisibility(event.currentTarget.value === "public" ? "public" : "private")}>
          <option value="private">People with an app account</option>
          <option value="public">Anyone with the link</option>
        </Select>
      </Field>
      {manifest.visibility === "private" && <Switch label="Passkeys only with closed signup" checked={keysOnly} onChange={on => onChange({
        manifest, initialSettings: { ...initialSettings, signInMethods: on ? ["passkey"] : ["password"], signupPolicy: { mode: "closed", allowlist: [] },
          modules: { ...project.modules, ...initialSettings?.modules, auth: { on: true } } },
      })} />}
      <Field label="Who can create an app account">
        <Select disabled={keysOnly} value={mode ?? ""} onChange={(event) => {
          const chosen = signupModes.find(item => item === event.currentTarget.value);
          if (chosen) changeSignup(chosen);
          else {
            const { signupPolicy, ...settings } = initialSettings ?? {};
            onChange({ manifest, initialSettings: Object.keys(settings).length ? settings : undefined });
          }
        }}>
          <option value="">Default ({signupModeCopy[defaultSignupMode(manifest.visibility)].label.toLowerCase()})</option>
          {firstPublishModes.map((item) => <option key={item} value={item}>{signupModeCopy[item].label}</option>)}
          {signupMode === "allowlist" && <option value="allowlist">Allowlist</option>}
        </Select>
      </Field>
      {Object.hasOwn(project.files, "functions.json") && <Switch checked={functions?.on === true} onChange={changeFunctions} label="Enable Functions in this build" />}
    </details>
  );
}
