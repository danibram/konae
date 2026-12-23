import { Download } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState, type ComponentProps, type ReactNode } from "react";
import type { DeploymentReceipt } from "../deployments/client";
import { releasedAt } from "../deployments/deployed-changes";
import type { MiniAppProject } from "../lib/types";
import { AccessRules } from "./AccessRules";
import { AddressSettings } from "./AddressSettings";
import { firstPublishAccess, signInFacts, type FirstAccessChoice } from "./app-access";
import { AppImport } from "./AppImport";
import { AppUsersView } from "./AppUsersView";
import { FeatureSettings } from "./FeatureSettings";
import { GeneralSettings } from "./GeneralSettings";
import { IntegrationsView } from "./IntegrationsView";
import type { SearchIndexSettings } from "./SearchIndexSettings";
import { useDraftedSections } from "./settings-drafts";
import { settingsSectionIds, settingsSections, type SettingsSection } from "./settings-sections";
import { SignInSettings } from "./SignInSettings";
import { Badge, Button, Select } from "./ui";
import { usePublishedModules } from "./use-published-modules";
import "./settings.css";

type Props = {
  project: MiniAppProject;
  deployment: DeploymentReceipt | null;
  otherNames: string[];
  ownerEmail?: string;
  isFormTemplate: boolean;
  section: SettingsSection;
  onSection: (section: SettingsSection) => void;
  changes: number;
  save: ComponentProps<typeof GeneralSettings>["save"];
  accessUndeployed: boolean;
  inviteFocus: number;
  firstAccess: FirstAccessChoice;
  onDelete: () => void;
  onMaintenance: (on: boolean) => void;
  onRename: (name: string) => void;
  onSetVisibility: ComponentProps<typeof AccessRules>["onSetVisibility"];
  onSetAccess: ComponentProps<typeof AccessRules>["onSetAccess"];
  onSaveSearch: ComponentProps<typeof SearchIndexSettings>["onSave"];
  onTestAccounts: () => void;
  onDeploy: () => void;
  onExport: () => void;
  onAddressMoved: (url: string) => void;
  onSignedOut: () => void;
};

const appliesText = { now: "Applies without a deploy", "on deploy": "Applies when you deploy" };

export function SettingsWorkspace({ project, deployment, otherNames, ownerEmail, isFormTemplate, section, onSection, changes, save, accessUndeployed, inviteFocus, firstAccess, onDelete, onMaintenance, onRename, onSetVisibility, onSetAccess, onSaveSearch, onTestAccounts, onDeploy, onExport, onAddressMoved, onSignedOut }: Props) {
  const deploymentId = deployment?.id;
  const visibility = project.manifest.visibility;
  const liveVisibility = deployment?.manifest.visibility;
  const modules = usePublishedModules(deploymentId, `${deployment ? releasedAt(deployment) : ""}-${changes}`, onSignedOut);
  const [visited, setVisited] = useState<ReadonlySet<SettingsSection>>(new Set([section]));
  const drafted = useDraftedSections(project.id);
  const pageRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    setVisited((current) => current.has(section) ? current : new Set([...current, section]));
    pageRef.current?.scrollTo({ top: 0 });
  }, [section]);
  const openUsers = useCallback(() => onSection("users"), [onSection]);
  const openSignIn = useCallback(() => onSection("sign-in"), [onSection]);
  const files = useMemo(() => Object.keys(project.files), [project.files]);
  const auth = modules.view?.modules.auth;
  const { methods } = signInFacts(auth);
  const authOn = auth?.state.on === true;

  const bodies: Record<SettingsSection, () => ReactNode> = {
    general: () => <GeneralSettings key={changes} projectId={project.id} name={project.name} liveName={deployment?.projectName} otherNames={otherNames} save={save} onRename={onRename} onDeploy={onDeploy} deploymentId={deploymentId} onMaintenance={onMaintenance} onDelete={onDelete} onSignedOut={onSignedOut} />,
    rules: () => <AccessRules actionsSource={project.files["actions.json"]} visibility={visibility} live={deployment ? { deploymentId: deployment.id, visibility: deployment.manifest.visibility, modules } : undefined} undeployed={accessUndeployed} onSignedOut={onSignedOut} onSetVisibility={onSetVisibility} onSetAccess={onSetAccess} onTestAccounts={onTestAccounts} onDeploy={onDeploy} />,
    "sign-in": () => <SignInSettings shown={section === "sign-in"} projectId={project.id} deploymentId={deploymentId} visibility={liveVisibility ?? firstAccess.visibility} url={deployment?.url ?? ""} modules={modules} proposed={deployment ? undefined : firstPublishAccess(project, firstAccess.visibility, firstAccess)} onDeploy={onDeploy} onOpenUsers={openUsers} />,
    users: () => <AppUsersView projectId={project.id} deploymentId={deploymentId} deploymentUrl={deployment?.url} appName={project.name} ownerEmail={ownerEmail} isFormTemplate={isFormTemplate} inviteFocus={inviteFocus} modules={modules} onSignedOut={onSignedOut} onOpenSignIn={openSignIn} onDeploy={onDeploy} />,
    addresses: () => <AddressSettings key={changes} projectId={project.id} deploymentId={deploymentId} usesPasskeys={authOn && methods.includes("passkey")} usesGoogle={authOn && methods.includes("google")} onSignedOut={onSignedOut} onAddressMoved={onAddressMoved} onDeploy={onDeploy} />,
    features: () => <FeatureSettings projectId={project.id} deploymentId={deploymentId} modules={modules} files={files} search={{ schema: project.files["schema.sql"], source: project.files["search.json"], onSave: onSaveSearch }} />,
    connections: () => <IntegrationsView modulesView={modules.view} projectId={project.id} deploymentId={deploymentId} deploymentUrl={deployment?.url} actionsSource={project.files["actions.json"]} />,
    move: () => <>
      <section className="domain-step" aria-label="Export">
        <h3>Export</h3>
        <p>{deployment ? "Download the app folder with its code, rules, rows, accounts and uploads. It runs on another machine once you set its secrets and API keys there, because those stay here." : "Download the app folder with its files. Accounts and data join the export after the first deploy."}</p>
        <Button onClick={onExport}><Download size={14} /> Export</Button>
      </section>
      {!deployment && <section className="domain-step" aria-label="Import">
        <h3>Import</h3>
        <p>Import replaces a published app with an exported folder. Deploy this app once, then import here.</p>
        <Button onClick={onDeploy}>Deploy</Button>
      </section>}
      {deployment && <AppImport deploymentId={deployment.id} project={{ id: project.id, name: project.name, slug: project.slug }} visibility={deployment.manifest.visibility} onImported={() => window.location.reload()} onSignedOut={onSignedOut} />}
    </>,
  };

  const { label, about, applies } = settingsSections[section];
  const main = settingsSectionIds.filter((id) => !settingsSections[id].group);
  const grouped = settingsSectionIds.filter((id) => settingsSections[id].group === "Access");
  const item = (id: SettingsSection) => <button key={id} type="button" aria-current={id === section ? "page" : undefined} onClick={() => onSection(id)}>
    {settingsSections[id].label}{drafted.has(id) && <span className="settings-unsaved" title="Not saved yet"><span className="sr-only">, not saved yet</span></span>}
  </button>;
  const choice = (id: SettingsSection) => <option key={id} value={id}>{settingsSections[id].label}{drafted.has(id) ? " (not saved)" : ""}</option>;

  return <section className="cap-workspace settings-workspace" aria-label="Settings">
    <div className="settings-frame">
      <nav className="settings-nav" aria-label="Settings sections">
        {item(main[0])}
        <div role="group" aria-labelledby="settings-access"><span id="settings-access">Access</span>{grouped.map(item)}</div>
        {main.slice(1).map(item)}
      </nav>
      <div className="settings-page" ref={pageRef}>
        <Select className="settings-picker" aria-label="Settings section" value={section} onChange={(event) => onSection(event.target.value as SettingsSection)}>
          {choice(main[0])}
          <optgroup label="Access">{grouped.map(choice)}</optgroup>
          {main.slice(1).map(choice)}
        </Select>
        <header className="settings-head">
          <h2>{label}</h2>
          {deployment && applies && <Badge tone={applies === "on deploy" ? "neutral" : "accent"}>{appliesText[applies]}</Badge>}
          <p>{about}</p>
        </header>
        {settingsSectionIds.map((id) => (visited.has(id) || id === section) && <div key={id} className="settings-body" data-section={id} hidden={id !== section}>{bodies[id]()}</div>)}
      </div>
    </div>
  </section>;
}
