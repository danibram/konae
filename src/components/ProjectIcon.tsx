import { useState } from "react";
import { ownerStorage } from "../deployments/deployed-changes";
import { Button, Dialog } from "./ui";
import { colors, motifs, motifNames, preference, saveMotif, suggestedMotif, type Motif } from "./project-motif";

const paths = Object.fromEntries(motifNames.map((name) => {
  const data = new Map<string, string>();
  motifs[name][1].split(" ").forEach((row, y) => [...row].forEach((key, x) => {
    if (key !== ".") data.set(key, (data.get(key) ?? "") + `M${x} ${y}h1v1h-1Z`);
  }));
  return [name, [...data]];
}));

export function ProjectIcon({ name, motif }: { name: string; motif?: Motif }) {
  const icon = motif ?? suggestedMotif(name);
  return <svg className="project-icon" aria-hidden="true" width="24" height="24" viewBox="0 0 11 11" shapeRendering="crispEdges" data-motif={icon}>
    {paths[icon].map(([key, path]) => <path key={key} fill={colors[key]} d={path} />)}
  </svg>;
}

export function SavedIcon({ owner, id, name }: { owner: string; id: string; name: string }) {
  return <ProjectIcon name={name} motif={preference(ownerStorage(owner), id)} />;
}

export function MotifOptions({ name, picked, choose }: { name: string; picked?: Motif; choose: (motif?: Motif) => void }) {
  return <>
    <Button onClick={() => choose()} aria-pressed={!picked}><ProjectIcon name={name} /> Match the title</Button>
    <div className="motifs">{motifNames.map((key) =>
      <Button key={key} onClick={() => choose(key)} aria-pressed={key === picked}>
        <ProjectIcon name={name} motif={key} />{key}
      </Button>)}</div>
  </>;
}

export function ProjectIconPicker({ owner, id, name }: { owner: string; id: string; name: string }) {
  const [picked, setPicked] = useState(() => preference(ownerStorage(owner), id));
  const [open, setOpen] = useState(false);
  const [error, setError] = useState(false);
  const choose = (motif?: Motif) => {
    if (!saveMotif(ownerStorage(owner), id, motif)) { setError(true); return; }
    setPicked(motif);
    setOpen(false);
  };
  return <>
    <button className="motif-trigger" type="button" aria-label={`Choose icon for ${name}`} title="Choose project icon" onClick={() => { setOpen(true); setError(false); }}>
      <ProjectIcon name={name} motif={picked} />
    </button>
    {open && <Dialog open title="Project icon" className="motif-dialog" onClose={() => setOpen(false)}>
      <div className="motif-body">
        <p>Choose an icon for <strong>{name}</strong> in this browser.</p>
        <MotifOptions name={name} picked={picked} choose={choose} />
        {error && <p role="alert">This browser could not save the icon.</p>}
      </div>
    </Dialog>}
  </>;
}
