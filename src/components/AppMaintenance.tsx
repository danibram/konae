import { useEffect } from "react";
import { Wrench } from "lucide-react";
import { readMaintenance, setMaintenance } from "../deployments/client";
import { usePublishedSetting } from "./use-published-setting";
import { Badge, Button, LoadingBlock } from "./ui";

export function AppMaintenance({ deploymentId, onChange, onSignedOut }: { deploymentId: string; onChange: (on: boolean) => void; onSignedOut: () => void }) {
  const { state, busy, pending, error, errorRef, save, retry } =
    usePublishedSetting(deploymentId, readMaintenance, onSignedOut);
  const on = state?.maintenance;
  useEffect(() => { if (on !== undefined) onChange(on); }, [on]);
  const change = (on: boolean) => save(() => setMaintenance(deploymentId, on, state?.maintenance ?? false));

  const own = state && state.maintenance && !state.installation;
  return <section className="domain-step" aria-label="Maintenance" aria-busy={busy || !state}>
    <header className="domain-heading"><Wrench size={20} /><h3>Maintenance</h3></header>
    {error && <p className="domain-error" role="alert" tabIndex={-1} ref={errorRef}>{error}</p>}
    {pending && <LoadingBlock label="Reading maintenance" rows={1} />}
    {!state && error && <Button onClick={retry}>Retry loading</Button>}
    {state && !pending && <>
      <div className="domain-status"><Badge tone={state.maintenance ? "warning" : "success"}>{state.maintenance ? "In maintenance" : "Serving"}</Badge></div>
      {state.installation
        ? <p>{state.installation}</p>
        : state.maintenance
          ? <p>{state.unreadable ? "The app's maintenance state cannot be read, so the app stays paused." : `Paused since ${new Date(state.since ?? 0).toLocaleString()}.`} Visitors see a maintenance page. Writes, signups, sign-ins, email, calls and scheduled runs wait until you take it out.</p>
          : <p>Pause the app while you move it or replace its data. Visitors see a maintenance page and nothing writes until you take it out.</p>}
      {!state.installation && <Button variant={own ? "primary" : "secondary"} loading={busy} onClick={() => void change(!own)}>{own ? "Take out of maintenance" : "Put in maintenance"}</Button>}
    </>}
  </section>;
}
