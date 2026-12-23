import { useEffect, useRef } from "react";

export function SettingResult({ error, notice }: { error?: string; notice?: string }) {
  const errorRef = useRef<HTMLParagraphElement>(null);
  useEffect(() => { if (error) errorRef.current?.scrollIntoView({ block: "nearest" }); }, [error]);
  return <>
    {error && <p className="settings-error" role="alert" ref={errorRef}>{error}</p>}
    <p className="settings-saved" role="status">{error ? "" : notice}</p>
  </>;
}
