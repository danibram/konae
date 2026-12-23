import { Check, Copy } from "lucide-react";
import { useState } from "react";
import { Button } from "./ui";

export function CopyButton({ label, value }: { label: string; value: string }) {
  const [feedback, setFeedback] = useState("");
  return <>
    <Button aria-label={label} onClick={async () => {
      try { await navigator.clipboard.writeText(value); setFeedback("Copied"); } catch { setFeedback("Could not copy. Select and copy the value above."); }
    }}>{feedback === "Copied" ? <Check size={14} /> : <Copy size={14} />}Copy</Button>
    {feedback && <small role="status">{feedback}</small>}
  </>;
}
