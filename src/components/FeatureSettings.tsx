import { useMemo, type ComponentProps, type ReactNode } from "react";
import { sdkContract, type SdkModule, type SdkModuleOption } from "../sdk/contract";
import { readModules, setModule, type ModuleRead } from "../deployments/client";
import { listTitles, missingNeeds, moduleTitle, neededBy, type ModuleSwitchStates } from "./module-needs";
import { SearchIndexSettings } from "./SearchIndexSettings";
import { useSettingsDraft } from "./settings-drafts";
import { settingsPath } from "./settings-sections";
import { SettingResult } from "./SettingResult";
import { Button, Field, Input, LoadingBlock, Select, Switch } from "./ui";
import { useModuleWrite, type PublishedModules } from "./use-published-modules";

type Props = {
  projectId: string;
  deploymentId?: string;
  modules: PublishedModules;
  files: string[];
  search: ComponentProps<typeof SearchIndexSettings>;
};

const features = sdkContract.modules.filter((module: SdkModule) => module.switch && module.settings === "features") as SdkModule[];

export function FeatureSettings({ projectId, deploymentId, modules, files, search }: Props) {
  const images = useMemo(() => files.filter((file) => file.startsWith("public/") && /\.(?:avif|gif|jpe?g|png|svg|webp)$/i.test(file)).map((file) => file.slice("public/".length)), [files]);

  if (!deploymentId) return <>
    <p className="settings-note">The first deploy turns on the features the app's files use. After that you can change them here.</p>
    <ul className="feature-list" aria-label="Features">
      {features.map((module) => <li key={module.name} className="feature">
        <header><div><h3>{module.title} <small className="feature-key">{module.name}</small></h3><p>{module.ownerSummary}</p></div></header>
        {module.name === "search" && <SearchIndexSettings {...search} />}
      </li>)}
    </ul>
  </>;
  if (!modules.view) return modules.error
    ? <div className="settings-error" role="alert">{modules.error} <Button size="sm" onClick={modules.reload}>Try again</Button></div>
    : <LoadingBlock label="Reading features" rows={4} />;

  const states: ModuleSwitchStates = Object.fromEntries(Object.entries(modules.view.modules).map(([name, module]) => [name, module.state]));
  return <ul className="feature-list" aria-label="Features">
    {features.filter((module) => modules.view?.modules[module.name]?.switch).map((module) => <Feature
      key={module.name} module={module} live={modules.view!.modules[module.name]} states={states} images={images}
      projectId={projectId} deploymentId={deploymentId} modules={modules}
    >{module.name === "search" && <SearchIndexSettings {...search} />}</Feature>)}
  </ul>;
}

type FeatureProps = {
  module: SdkModule;
  live: ModuleRead["modules"][string];
  states: ModuleSwitchStates;
  images: string[];
  projectId: string;
  deploymentId: string;
  modules: PublishedModules;
  children?: ReactNode;
};

function Feature({ module, live, states, images, projectId, deploymentId, modules, children }: FeatureProps) {
  const [draft, setDraft] = useSettingsDraft<Record<string, unknown>>(projectId, "features", module.name);
  const { error, notice, saving, disabled, run, clear } = useModuleWrite(modules, module.name);
  const on = live.state.on === true;
  const values: Record<string, unknown> = { ...live.state, ...draft };
  const missing = on ? [] : missingNeeds(module.name, states);
  const dependents = on ? neededBy(module.name, states) : [];
  const locked = missing.length > 0 || dependents.length > 0;
  const reasonId = `feature-${module.name}-reason`;

  const turn = (names: string[], next: boolean) => run(async (accept) => {
    let view = await readModules(deploymentId);
    for (const name of names) {
      if (view.modules[name].state.on === next) continue;
      view = await setModule(deploymentId, name, view.modules[name].state, next);
      accept(view);
      if (view.modules[name].state.on !== next) throw new Error(`${moduleTitle(name)} is still ${next ? "off" : "on"}. Try again.`);
    }
    return `${listTitles(names)} ${names.length > 1 ? "are" : "is"} ${next ? "on" : "off"} in the live app.`;
  });

  const save = () => run(async (accept) => {
    const view = await setModule(deploymentId, module.name, live.state, undefined, draft);
    accept(view);
    setDraft(undefined);
    return module.name === "seo" ? "Saved. What the live app does now is below." : "Saved. The live app uses it now.";
  });

  const change = (key: string, value: unknown) => {
    const next = { ...draft, [key]: value };
    for (const [name, wanted] of Object.entries(next)) if (wanted === (live.state[name] ?? null)) delete next[name];
    setDraft(Object.keys(next).length ? next : undefined);
    clear();
  };

  const options = module.options.length > 0 && <div className="feature-options">
    {module.options.map((option) => <FeatureOption key={option.key} option={option} value={values[option.key] ?? null} images={images} disabled={disabled} onChange={(value) => change(option.key, value)} />)}
    {draft && <div className="settings-actions">
      <Button variant="primary" loading={saving} disabled={disabled} onClick={() => void save()}>Save changes</Button>
      <Button disabled={disabled} onClick={() => setDraft(undefined)}>Discard</Button>
      <span>Not saved yet</span>
    </div>}
  </div>;

  return <li className="feature" id={`feature-${module.name}`} aria-label={module.title} aria-busy={saving || undefined}>
    <header>
      <div>
        <h3>{module.title} <small className="feature-key">{module.name}</small></h3>
        <p>{module.ownerSummary}</p>
      </div>
      <Switch label={module.title} state={on ? "On" : "Off"} checked={on} disabled={disabled || locked} describedBy={locked ? reasonId : undefined} onChange={(next) => void turn([module.name], next)} />
    </header>
    {missing.length > 0 && <div className="feature-needs">
      <span id={reasonId}>Needs {listTitles(missing)}.</span>
      <Button size="sm" loading={saving} disabled={disabled} onClick={() => void turn([...missing, module.name], true)}>Turn on with {listTitles(missing)}</Button>
    </div>}
    {dependents.length > 0 && <p id={reasonId} className="feature-needs">{listTitles(dependents)} {dependents.length > 1 ? "need" : "needs"} it, so it stays on.</p>}
    <SettingResult error={error} notice={notice} />
    {options && (on || draft ? options : <details><summary>Options</summary>{options}</details>)}
    {on && statusByModule[module.name]?.(live.current)}
    {children && (on ? children : <details><summary>Options</summary>{children}</details>)}
  </li>;
}

function FeatureOption({ option, value, images, disabled, onChange }: { option: SdkModuleOption; value: unknown; images: string[]; disabled: boolean; onChange: (value: unknown) => void }) {
  if (option.type === "boolean") return <Switch checked={value === true} label={option.label} disabled={disabled} onChange={onChange} />;
  const field = { label: option.label, help: option.help };
  if (option.type === "enum" || option.valuesFrom === "app-images") {
    const isEnum = option.type === "enum";
    const selected = String(value ?? "");
    const choices = isEnum ? option.values ?? [] : images;
    const listed = !isEnum && selected && !choices.includes(selected) ? [selected, ...choices] : choices;
    const help = !isEnum && listed.length === 0 ? "Add an image under public/ in Files and deploy. Then choose it here." : option.help;
    return <Field label={option.label} help={help}>
      <Select value={selected} disabled={disabled} onChange={(event) => onChange(event.target.value || null)}>
        <option value="">{isEnum ? option.defaultLabel ?? "Use the default" : "No image"}</option>
        {listed.map((item) => <option key={item} value={item}>{isEnum ? option.valueLabels?.[item] ?? item : item}</option>)}
      </Select>
    </Field>;
  }
  return <Field {...field}>
    <Input type={option.type === "number" ? "number" : "text"} value={String(value ?? "")} disabled={disabled} onChange={(event) => onChange(event.target.value || null)} />
  </Field>;
}

function isRecord(value: unknown): value is Record<string, any> {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}

function SeoStatus({ current }: { current: unknown }): ReactNode {
  if (!isRecord(current) || !isRecord(current.canonical) || typeof current.canonical.url !== "string" || typeof current.canonical.reason !== "string" || !Array.isArray(current.excluded)) return null;
  if (current.listed === false) return <section className="feature-current" aria-label="Search listing current behavior">
    <h4>What it does now</h4>
    <p>This app is private, so search engines cannot list it. {settingsPath("rules")} has who can open the app.</p>
  </section>;
  const canonical = current.canonical;
  const excluded = current.excluded.filter((page): page is { page: string; reason: string } => isRecord(page) && typeof page.page === "string" && typeof page.reason === "string");
  return <section className="feature-current" aria-label="Search listing current behavior">
    <h4>What it does now</h4>
    <p>Search engines see <a href={canonical.url} target="_blank" rel="noreferrer">{canonical.url}</a>. {canonical.reason} Its addresses are in {settingsPath("addresses")}.</p>
    <p><a href={new URL("sitemap.xml", canonical.url.endsWith("/") ? canonical.url : `${canonical.url}/`).toString()} target="_blank" rel="noreferrer">Open sitemap</a></p>
    {excluded.length > 0 && <>
      <h4>Pages left out</h4>
      <ul>{excluded.map((page) => <li key={page.page}>{page.page}: {page.reason}</li>)}</ul>
    </>}
  </section>;
}

function FunctionsStatus({ current }: { current: unknown }): ReactNode {
  if (!isRecord(current) || !Array.isArray(current.crons)) return null;
  const jobs = current.crons.filter((id): id is string => typeof id === "string");
  return <section className="feature-current" aria-label="Published cron jobs">
    <h4>Published cron jobs</h4>
    {jobs.length ? <ul>{jobs.map((id) => <li key={id}><code>{id}</code></li>)}</ul> : <p>No cron jobs in this release.</p>}
  </section>;
}

function HttpStatus(): ReactNode {
  return <p className="settings-note">Its secrets and keys are in {settingsPath("connections")}.</p>;
}

const statusByModule: Record<string, (current: unknown) => ReactNode> = {
  seo: (current) => <SeoStatus current={current} />,
  functions: (current) => <FunctionsStatus current={current} />,
  http: () => <HttpStatus /> };
