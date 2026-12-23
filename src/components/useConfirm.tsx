import { useState } from "react";
import { useAccessAction } from "./access-requests";
import { Button, Dialog, Outcome } from "./ui";

type Confirm = { title: string; description: string; action: string; done?: string; run: () => Promise<unknown> };

export function useConfirm(onSignedOut: () => void) {
  const [confirm, setConfirm] = useState<Confirm | null>(null);
  const [error, setError] = useState("");
  const [outcome, setOutcome] = useState("");
  const { busy, run } = useAccessAction(onSignedOut, setError);
  const close = () => { if (!busy) { setConfirm(null); setError(""); } };
  const dialog = <>
    <Outcome text={outcome} />
    {confirm && <Dialog title={confirm.title} description={confirm.description} onClose={close} footer={<>
      <Button onClick={close}>Cancel</Button>
      <Button variant="danger" loading={busy} onClick={() => void run(async () => {
        await confirm.run();
        setConfirm(null);
        setOutcome(confirm.done ?? "");
      })}>{confirm.action}</Button>
    </>}>
      {error ? <div className="ui-dialog-body"><div className="access-error" role="alert">{error}</div></div> : <span />}
    </Dialog>}
  </>;
  return { ask: (next: Confirm) => { setOutcome(""); setConfirm(next); }, clear: () => setOutcome(""), dialog };
}
