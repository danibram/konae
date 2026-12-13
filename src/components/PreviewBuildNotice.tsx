import { ExternalLink, Monitor, RefreshCw } from "lucide-react";
import { Button } from "./ui";

type Props = {
  reason: string;
  detail: string;
  publishedUrl?: string;
  previous: boolean;
  onRetry: () => void;
};

export function PreviewBuildNotice({ reason, detail, publishedUrl, previous, onRetry }: Props) {
  return (
    <section className={`preview-build ${previous ? "is-previous" : "is-empty"}`} aria-label="Preview build">
      <div className="preview-build-content">
        <div role="status">
          <h3><Monitor size={18} aria-hidden="true" />{previous ? "Showing the previous preview" : "Preview unavailable"}</h3>
          <p>{reason}{publishedUrl && " The published app is unchanged."}</p>
        </div>
        <div className="preview-build-actions">
          {publishedUrl && <a className="ui-button ui-button-sm ui-button-primary" href={publishedUrl} target="_blank" rel="noopener">
            Open published app <ExternalLink size={13} aria-hidden="true" />
          </a>}
          <Button size="sm" onClick={onRetry}><RefreshCw size={13} aria-hidden="true" /> Retry preview</Button>
        </div>
        <details>
          <summary>Build details</summary>
          <pre role="region" aria-label="Build details" tabIndex={0}>{detail}</pre>
        </details>
      </div>
    </section>
  );
}
