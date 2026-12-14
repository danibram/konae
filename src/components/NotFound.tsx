import { ArrowLeft } from "lucide-react";
import { Card } from "./ui";

export function NotFound({ what, path }: { what: "page" | "project"; path: string }) {
  const project = what === "project";
  return (
    <div className="platform-page" data-flavor="refugio">
      <header className="platform-header">
        <a className="platform-brand" href="/"><img className="konae-mark" src="/favicon.svg" alt="" width="26" height="25" />Konae</a>
        <a className="ui-button ui-button-sm platform-back" href="/"><ArrowLeft size={14} /> Back to projects</a>
      </header>
      <main className="platform-main">
        <Card className="platform-card">
          <h1>{project ? "Project not found" : "Page not found"}</h1>
          <p className="platform-lead">
            {project
              ? "This workspace has no project at that address. It may have been deleted, or it belongs to another owner account."
              : "Konae has no page at that address."}
          </p>
          <p className="platform-note"><code>{path}</code></p>
          <div className="platform-actions">
            <a className="ui-button ui-button-primary" href="/"><ArrowLeft size={14} /> Back to projects</a>
          </div>
        </Card>
      </main>
    </div>
  );
}
