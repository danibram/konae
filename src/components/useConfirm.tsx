import { useState } from "react";
import { useAccessAction } from "./access-requests";
import { Button, Dialog } from "./ui";

type Confirm = { title: string; description: string; action: string; run: () => Promise<unknown> } | null;

export function useConfirm(onSignedOut: () => void) {
  const [confirm, setConfirm] = useState<Confirm>(null);
  const [error, setError] = useState("");
  const { busy, run } = useAccessAction(onSignedOut, setError);
  const close = () => { if (!busy) { setConfirm(null); setError(""); } };
  const dialog = confirm && (
    <Dialog title={confirm.title} description={confirm.description} onClose={close} footer={<>
      <Button onClick={close}>Cancel</Button>
      <Button variant="danger" loading={busy} onClick={() => void run(async () => {
        await confirm.run();
        setConfirm(null);
      })}>{confirm.action}</Button>
    </>}>
      {error ? <div className="ui-dialog-body"><div className="access-error" role="alert">{error}</div></div> : <span />}
    </Dialog>
  );
  return { ask: setConfirm, dialog };
}

