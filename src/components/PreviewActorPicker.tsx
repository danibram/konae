import { useEffect, useState } from "react";
import type { MiniAppRuntimeHost, PreviewActor } from "../runtime/host";
import { Select } from "./ui";

type Props = { host: MiniAppRuntimeHost; label: string; onChange: () => void };

export function PreviewActorPicker({ host, label, onChange }: Props) {
  const [actor, setActor] = useState(host.getPreviewActor());
  useEffect(() => host.subscribeSession(() => setActor(host.getPreviewActor())), [host]);
  return <label className="preview-actor-picker">{label}
    <Select aria-label={label} value={actor} onChange={(event) => {
      host.setPreviewActor(event.target.value as PreviewActor);
      onChange();
    }}>
      <option value="guest">Signed out</option>
      <option value="alice">Alice</option>
      <option value="bob">Bob</option>
    </Select>
  </label>;
}
