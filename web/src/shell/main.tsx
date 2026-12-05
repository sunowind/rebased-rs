// Entry point of the desktop workbench shell (Wave 1 P0-D).
import { render } from 'preact';
import '../lib/base.css';
import './shell.css';
import { App } from './App';

render(<App />, document.getElementById('app')!);
