import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';
import { App } from '../../shell/App';
import { changeKey } from '../changesTree';
import type { Change } from '../../types/bindings';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
installDomShims();

afterEach(() => {
  cleanup();
  rpcTransport.reset();
});

const paths: Change[] = [
  { root: '/tmp/qa/alpha', path: 'scope/chosen.txt', status: 'M' },
  { root: '/tmp/qa/alpha', path: 'scope/keep.txt', status: 'M' },
  { root: '/tmp/qa/beta', path: 'scope/chosen.txt', status: 'M' },
];

async function open() {
  rpcTransport.replies({
    appGetState: {
      repos: [],
      recentRepos: [],
      activeRepo: null,
      theme: { themeClass: 'ij-light', dark: false },
      settings: {},
    },
    appGetConsoleHistory: [],
    dialogSubmit: { ok: true },
    dialogCancel: undefined,
  });
  await act(() => {
    render(<App />);
  });
  act(() => {
    rpcTransport.emitEvent('appDialogOpenEvent', {
      dialogId: 'shelve-dialog',
      kind: 'commit.shelve',
      props: { files: paths, selected: paths.map(changeKey), name: 'Initial name', groupByDirectory: true },
    });
  });
  return within(screen.getByRole('dialog', { name: 'Shelve Changes' }));
}

function checkbox(dialog: ReturnType<typeof within>, label: string) {
  const title = dialog.getByText(label, { exact: true }) as HTMLElement;
  return title.closest('[role="treeitem"]')!.querySelector<HTMLInputElement>('input.tree-check')!;
}

it('uses the exact selected group and file, disables an empty selection, and submits the edited name', async () => {
  const dialog = await open();
  const submit = dialog.getByRole('button', { name: 'Shelve Changes' }) as HTMLButtonElement;
  const alpha = checkbox(dialog, 'alpha');
  const beta = checkbox(dialog, 'beta');
  expect(alpha.checked && beta.checked).toBe(true);
  fireEvent.click(beta);
  expect(beta.checked).toBe(false);
  fireEvent.click(alpha);
  expect(submit.disabled).toBe(true);
  fireEvent.click(submit);
  expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
  fireEvent.click(alpha);
  fireEvent.click(checkbox(dialog, 'keep.txt'));
  expect(submit.disabled).toBe(false);
  fireEvent.input(dialog.getByRole('textbox'), { target: { value: 'My exact shelf' } });
  await act(async () => {
    fireEvent.click(submit);
  });
  expect(rpcTransport.last('dialogSubmit')?.args).toEqual([
    'shelve-dialog',
    { keys: [changeKey(paths[0])], name: 'My exact shelf' },
  ]);
  expect(screen.queryByRole('dialog', { name: 'Shelve Changes' })).toBeNull();
});

it('cancels edited scope and name without calling submit', async () => {
  const dialog = await open();
  fireEvent.click(checkbox(dialog, 'alpha'));
  fireEvent.input(dialog.getByRole('textbox'), { target: { value: 'Do not save this' } });
  await act(async () => {
    fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
  });
  expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
  expect(rpcTransport.last('dialogCancel')?.args).toEqual(['shelve-dialog']);
  expect(screen.queryByRole('dialog', { name: 'Shelve Changes' })).toBeNull();
});
