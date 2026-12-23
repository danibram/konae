import type { DeploymentVisibility } from "../deployments/manifest";
import { ArrowUpRight } from "lucide-react";
import { useEffect, useState } from "react";
import { exactTime, relativeTime } from "../lib/relative-time";
import "./app-status.css";

export type AppStatusProps = {
  url?: string | null;
  publishedAt?: number;
  visibility?: DeploymentVisibility;
  draftVisibility?: DeploymentVisibility;
  maintenance?: boolean;
  onMaintenance?: () => void;
  className?: string;
};

export function AppStatus({ url, publishedAt, visibility, draftVisibility, maintenance, onMaintenance, className }: AppStatusProps) {
  const publishedTime = useRelativeTime(publishedAt);
  if (!url) {
    return <span className={["app-status", className].filter(Boolean).join(" ")} data-state="draft">
      <span className="app-status-state">Draft</span>
    </span>;
  }
  const address = url.replace(/^https?:\/\//, "").replace(/\/$/, "");
  return <span className={["app-status", className].filter(Boolean).join(" ")} data-state={maintenance ? "maintenance" : "published"}>
    {maintenance && onMaintenance
      ? <button type="button" className="app-status-state" title="Visitors see a maintenance page. Open Settings to end it." onClick={onMaintenance}>In maintenance</button>
      : <span className="app-status-state">{maintenance ? "In maintenance" : "Published"}</span>}
    {visibility && <span className="app-status-access">
      {visibility === "private" ? "Private" : "Public"}
      {draftVisibility && visibility !== draftVisibility && <span> · {draftVisibility} on deploy</span>}
    </span>}
    <a className="app-status-address" href={url} target="_blank" rel="noopener" title={`Open ${address} in a new tab`}>
      <span>{address}</span><ArrowUpRight size={12} aria-hidden="true" />
    </a>
    {publishedAt !== undefined && <time className="app-status-time" dateTime={new Date(publishedAt).toISOString()} title={`Published ${exactTime(publishedAt)}`}>{publishedTime}</time>}
  </span>;
}

export function useRelativeTime(at?: number) {
  const [now, setNow] = useState(Date.now);
  const enabled = at !== undefined;
  useEffect(() => {
    if (!enabled) return;
    const timer = window.setInterval(() => setNow(Date.now()), 60_000);
    return () => window.clearInterval(timer);
  }, [enabled]);
  return at === undefined ? "" : relativeTime(at, now);
}

const undeployedTitle = "The editor holds changes the published app does not run yet. Deploy changes to publish them.";

export function UndeployedMarker({ onDeploy, className }: { onDeploy?: () => void; className?: string }) {
  const classes = ["app-status-changes", className].filter(Boolean).join(" ");
  return onDeploy
    ? <button type="button" className={classes} title={undeployedTitle} onClick={onDeploy}>Changes not deployed</button>
    : <span className={classes} title={undeployedTitle}>Changes not deployed</span>;
}
