import { render } from "preact";

// Wave 5 (P4-C) replaces this placeholder with the three-pane merge editor
// (Yours / Result / Theirs) driven by rebased-merge-wasm, including the
// `merge:closeRequested -> flushAndClose` window-close handshake.
function App() {
  return <div class="merge-placeholder">Rebased — merge window placeholder (Wave 5, P4-C)</div>;
}

const root = document.getElementById("app");
if (root) {
  render(<App />, root);
}
