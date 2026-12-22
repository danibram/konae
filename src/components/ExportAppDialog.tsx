import { Button, Dialog } from "./ui";

export function ExportAppDialog({ name, onClose, onDownload }: { name: string; onClose: () => void; onDownload: () => void }) {
  return <Dialog title={`Export ${name} with its data?`} onClose={onClose} footer={<>
    <Button onClick={onClose}>Cancel</Button>
    <Button variant="primary" onClick={() => { onClose(); onDownload(); }}>Download app folder</Button>
  </>}>
    <div className="ui-dialog-body">
      <p>The folder includes the app's code and rules. It can contain user accounts, private rows and uploaded files. Keep the download private.</p>
      <p>To share the app, copy its address or invite people in Settings &gt; Access &gt; Users. An invitation lets them use the app without giving them access to the editor.</p>
    </div>
  </Dialog>;
}
