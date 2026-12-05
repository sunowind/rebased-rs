import { render } from "preact";

// Wave 1 (P0-D) replaces this placeholder with the real desktop workbench
// shell: Overlay title toolbar, multi-repo tabs, Branches Popup, Git Console,
// ModalHost. Wire contract is frozen in docs/CONTRACTS.md.
function App() {
  return <div class="shell-placeholder">Rebased — shell placeholder (Wave 1, P0-D)</div>;
}

const root = document.getElementById("app");
if (root) {
  render(<App />, root);
}
