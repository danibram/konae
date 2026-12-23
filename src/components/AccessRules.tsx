import type { DeploymentVisibility } from "../deployments/manifest";
import { actionsForDisplay, routeCallers } from "../kernel/actions";
import { actionSentence, actionTitle, deployReadiness } from "./action-readiness";
import { visibilityCopy } from "./app-access";
import { Alert, Button, Card, Field, Select } from "./ui";
import "./app-access.css";

type Props = {
  actionsSource?: string;
  visibility: DeploymentVisibility;
  liveVisibility?: DeploymentVisibility;
  undeployed: boolean;
  onSetVisibility: (visibility: DeploymentVisibility) => void;
  onSetAccess: (name: string, access: "anonymous" | "authenticated") => void;
  onTestAccounts: () => void;
  onDeploy: () => void;
};

export function AccessRules({ actionsSource, visibility, liveVisibility, undeployed, onSetVisibility, onSetAccess, onTestAccounts, onDeploy }: Props) {
  const refusal = actionsSource ? deployReadiness({ files: { "actions.json": actionsSource } }).refusal : null;
  const actions = actionsForDisplay(actionsSource);
  return (
    <div className="access-view rules-view">
      {liveVisibility && undeployed && <Alert tone="info" action={<Button size="sm" onClick={onDeploy}>Review and deploy</Button>}>
        The live app still uses the earlier rules.{liveVisibility !== visibility && ` It is ${liveVisibility} now and becomes ${visibility} when you deploy.`}
      </Alert>}
      <Card className="access-card" role="group" aria-label="Who can open the app">
        <Field label="Who can open the app" help={visibilityCopy[visibility].sentence}>
          <Select value={visibility} onChange={(event) => onSetVisibility(event.target.value === "private" ? "private" : "public")}>
            <option value="public">Anyone with the link</option>
            <option value="private">People with an app account</option>
          </Select>
        </Field>
      </Card>
      <Card className="access-card" role="group" aria-label="Who can run each action">
        <h3>Who can run each action</h3>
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
