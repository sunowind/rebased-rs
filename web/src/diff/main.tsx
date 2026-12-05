import { render } from "preact";

// Wave 2 (P1-E) replaces this placeholder with the standalone CodeMirror 6
// DiffViewer (side-by-side / unified) and the BlameView entry.
function App() {
  return <div class="diff-placeholder">Rebased — diff window placeholder (Wave 2, P1-E)</div>;
}

const root = document.getElementById("app");
if (root) {
  render(<App />, root);
}
