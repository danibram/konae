import { setModule } from "../deployments/client";
import { visibilityAfterDeploy, type DeploymentVisibility } from "../deployments/manifest";
import { actionsForDisplay, routeCallers } from "../kernel/actions";
import { actionSentence, actionTitle, deployReadiness } from "./action-readiness";
import { signInFacts, visibilityCopy } from "./app-access";
import { useConfirm } from "./useConfirm";
import { useModuleWrite, type PublishedModules } from "./use-published-modules";
import { Alert, Badge, Button, Card, Field, Outcome, Select } from "./ui";
import "./app-access.css";

type Live = { deploymentId: string; visibility: DeploymentVisibility; modules: PublishedModules };
type Props = {
  actionsSource?: string;
  visibility: DeploymentVisibility;
  live?: Live;
  undeployed: boolean;
  onSetVisibility: (visibility: DeploymentVisibility) => void;
  onSetAccess: (name: string, access: "anonymous" | "authenticated") => void;
  onTestAccounts: () => void;
  onDeploy: () => void;
  onSignedOut: () => void;
};

export function AccessRules({ actionsSource, visibility: draft, live, undeployed, onSetVisibility, onSetAccess, onTestAccounts, onDeploy, onSignedOut }: Props) {
  const refusal = actionsSource ? deployReadiness({ files: { "actions.json": actionsSource } }).refusal : null;
  const actions = actionsForDisplay(actionsSource);
  const visibility = visibilityAfterDeploy(live?.visibility, draft);
  return (
    <div className="access-view rules-view">
      {live && undeployed && <Alert tone="info" action={<Button size="sm" onClick={onDeploy}>Review and deploy</Button>}>
        The live app still uses the earlier rules.{live.visibility !== visibility && ` It is ${live.visibility} now and becomes ${visibility} when you deploy.`}
      </Alert>}
      {live ? <LiveVisibility {...live} onChanged={onSetVisibility} onSignedOut={onSignedOut} /> : <Card className="access-card" role="group" aria-label="Who can open the app">
        <Field label="Who can open the app" help={visibilityCopy[visibility].sentence}>
          <VisibilitySelect value={visibility} onChange={onSetVisibility} />
        </Field>
      </Card>}
      <Card className="access-card" role="group" aria-label="Who can run each action">
        <header className="access-card-head"><h3>Who can run each action</h3>{live && <Badge>Applies when you deploy</Badge>}</header>
        {actions.length === 0 && !refusal && <p className="access-note">This app has no actions yet. An action is one thing people can do with its data, such as adding a task.</p>}
        {actions.length > 0 && <p className="access-note">These rules say who can run an action. To see which rows it returns, add a test row as Alice and check what Bob can see. <button type="button" className="link-button" onClick={onTestAccounts}>Test with two accounts</button></p>}
        {visibility === "private" && actions.length > 0 && <p className="access-note">People need an app account to use this private app, so every action needs one too.</p>}
        {refusal && <p className="cap-error">actions.json does not parse, so no rule can be shown or changed here. {refusal}</p>}
        {actions.length > 0 && <ul className="rule-list">
          {actions.map((action) => {
            const title = actionTitle(action.name);
            const needsAccount = action.bindings.some((binding) => binding.source === "actor");
            const editable = visibility === "public" && !(needsAccount && action.access === "authenticated") && action.access !== "scheduled" && !action.schedule
              && !(action.http && routeCallers(action.http, visibility));
            return <li key={action.name}>
              <div className="rule-text">
                <strong>{title}</strong>
                <span>{actionSentence(action, visibility)}{needsAccount && visibility === "public" && " It uses the person's account, so it always needs one."}</span>
              </div>
              {editable && <Select
                aria-label={`Who can ${title.toLowerCase()}`}
                value={action.access === "anonymous" ? "anonymous" : "authenticated"}
                onChange={(event) => onSetAccess(action.name, event.target.value === "anonymous" ? "anonymous" : "authenticated")}
              >
                <option value="anonymous">Anyone</option>
                <option value="authenticated">A signed-in person</option>
              </Select>}
            </li>;
          })}
        </ul>}
      </Card>
    </div>
  );
}

function VisibilitySelect({ value, disabled, onChange }: { value: DeploymentVisibility; disabled?: boolean; onChange: (visibility: DeploymentVisibility) => void }) {
  return <Select aria-label="Who can open the app" value={value} disabled={disabled} onChange={(event) => onChange(event.target.value === "private" ? "private" : "public")}>
    <option value="public">Anyone with the link</option>
    <option value="private">People with an app account</option>
  </Select>;
}

function LiveVisibility({ deploymentId, visibility, modules, onChanged, onSignedOut }: Live & { onChanged: (visibility: DeploymentVisibility) => void; onSignedOut: () => void }) {
  const { error, notice, disabled, run } = useModuleWrite(modules, "auth-visibility", "auth");
  const confirm = useConfirm(onSignedOut);
  const auth = modules.view?.modules.auth;
  const apply = (next: DeploymentVisibility) => run(async (accept) => {
    const open = auth!.state.on && signInFacts(auth).policy?.mode === "open";
    const view = await setModule(deploymentId, "auth", auth!.state, next === "private" ? true : undefined, { visibility: next });
    accept(view);
    if ((view.modules.auth.current as { visibility?: string } | undefined)?.visibility !== next) throw new Error("The live app does not show the change yet. Reload and check it before trying again.");
    onChanged(next);
    return next === "public" ? "The app is public now. Anyone with the link can open it."
      : `The app is private now. People sign in on Konae's page before it loads.${open ? " Open signup became Invitation only, so invite the people who should enter." : ""}`;
  });
  return <Card className="access-card" role="group" aria-label="Who can open the app">
    <header className="access-card-head"><h3>Who can open the app</h3><Badge tone="accent">Applies without a deploy</Badge></header>
    <Field label="Access" help={`${visibilityCopy[visibility].sentence} Changing this leaves the app's files, rows and accounts as they are.`}>
      <VisibilitySelect value={visibility} disabled={!auth || disabled} onChange={(next) => {
        if (next === visibility) return;
        if (next === "private") void apply(next);
        else confirm.ask({
          title: "Make this app public?",
          description: "Anyone with the link will be able to open it and run every action marked Anyone. This applies at once.",
          action: "Make it public",
          run: () => apply(next),
        });
      }} />
    </Field>
    {(error || modules.error) && <div className="access-error" role="alert">{error || modules.error}</div>}
    <Outcome text={notice ?? ""} />
    {confirm.dialog}
  </Card>;
}
