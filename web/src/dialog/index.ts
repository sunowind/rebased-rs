// The floating modal dialog system (docs/PLAN.md §3.2): the full set of IntelliJ dialogs of the
// original VS Code extension webview (vendor `src/webview/dialog/**`), rebuilt as components that
// mount into the desktop shell's <ModalHost> (web/src/shell/ModalHost.tsx):
//
//   import { DialogView } from '../dialog';
//   modals.push({ key, render: close => (
//     <DialogView kind="commit.stash" props={payload} dialogId={id}
//                 onSubmit={value => call('dialog.submit', { id, value })}
//                 onCancel={() => call('dialog.cancel', { id })} />) });
//
// Importing this module registers every dialog (side effects of ./dialogs); <DialogFrame> adapts
// the IntelliJ DialogWrapper look to the New UI variables and the modal host's Esc / Enter paths.
import './dialog.css';
import './dialogs';

export { registerDialog, getDialog, dialogKinds } from './registry';
export type { DialogProps } from './registry';
export { DialogFrame, DialogView, Group, Row, useDialogRpc, useEscClaim } from './frame';
