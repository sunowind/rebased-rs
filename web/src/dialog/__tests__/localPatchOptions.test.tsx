import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';
import { App } from '../../shell/App';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onCloseRequested: async () => () => {} }),
}));
installDomShims();
afterEach(() => {
  cleanup();
  rpcTransport.reset();
});

const key = '/fixtures/A\0selected.txt';
const open = async (toClipboard: boolean) => {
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
  act(() =>
    rpcTransport.emitEvent('appDialogOpenEvent', {
      dialogId: 'local-patch',
      kind: 'commit.createPatch',
      props: {
        files: [{ root: '/fixtures/A', path: 'selected.txt', status: 'M', key }],
        selected: [key],
        path: '',
        basePath: '',
        encoding: 'utf8',
        groupByDirectory: false,
        reverse: false,
        toClipboard,
      },
    }),
  );
  const dialog = within(screen.getByRole('dialog', { name: 'Create Patch' }));
  return {
    dialog,
    fields: dialog.getAllByRole('textbox') as HTMLInputElement[],
    submit: dialog.getByRole('button', { name: 'Create Patch' }) as HTMLButtonElement,
  };
};

it('requires a file destination when the file radio is enabled and submits edited Base/Reverse', async () => {
  const {
    dialog,
    fields: [file, base],
    submit,
  } = await open(true);
  const browse = document.querySelector<HTMLButtonElement>('button[data-tip="Save Patch to"]')!;
  expect(file.disabled && browse.disabled).toBe(true);
  fireEvent.click(dialog.getByRole('radio', { name: 'To file:' }));
  expect(file.disabled || browse.disabled).toBe(false);
  fireEvent.input(file, { target: { value: '   ' } });
  expect(submit.disabled).toBe(true);
  fireEvent.click(submit);
  expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
  fireEvent.input(file, { target: { value: ' /tmp/fixture-only.patch ' } });
  fireEvent.input(base, { target: { value: ' /tmp/fixtures ' } });
  fireEvent.click(dialog.getByRole('checkbox', { name: 'Reverse patch' }));
  await act(async () => {
    fireEvent.click(submit);
  });
  expect(rpcTransport.last('dialogSubmit')?.args).toEqual([
    'local-patch',
    {
      keys: [key],
      toClipboard: false,
      path: '/tmp/fixture-only.patch',
      basePath: '/tmp/fixtures',
      reverse: true,
      encoding: 'utf8',
    },
  ]);
  expect(rpcTransport.callsOf('dialogCreatePatchBrowseFile')).toHaveLength(0);
});

it('switching to clipboard disables both file controls and waits for submit', async () => {
  const {
    dialog,
    fields: [file],
    submit,
  } = await open(false);
  fireEvent.click(dialog.getByRole('radio', { name: 'To clipboard' }));
  expect(file.disabled).toBe(true);
  expect(document.querySelector<HTMLButtonElement>('button[data-tip="Save Patch to"]')?.disabled).toBe(true);
  expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
  await act(async () => {
    fireEvent.click(submit);
  });
  expect(rpcTransport.last('dialogSubmit')?.args).toEqual([
    'local-patch',
    {
      keys: [key],
      toClipboard: true,
      path: '',
      basePath: '',
      reverse: false,
      encoding: 'utf8',
    },
  ]);
});

it.each([false, true])('cancels without submitting for toClipboard=%s', async (target) => {
  const {
    dialog,
    fields: [file, base],
  } = await open(target);
  if (!target) fireEvent.input(file, { target: { value: '/tmp/no-file.patch' } });
  fireEvent.input(base, { target: { value: '/tmp/fixtures' } });
  fireEvent.click(dialog.getByRole('checkbox', { name: 'Reverse patch' }));
  await act(async () => {
    fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
  });
  expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
  expect(rpcTransport.last('dialogCancel')?.args).toEqual(['local-patch']);
});
it('applies distinct native-picker response fields, preserves them on null, and never exports from Browse', async () => {
  const {
    dialog,
    fields: [file, base],
  } = await open(false);
  const fileButton = document.querySelector<HTMLButtonElement>('button[data-tip="Save Patch to"]')!;
  const baseButton = document.querySelector<HTMLButtonElement>('button[data-tip="Select Base Directory for Patch"]')!;
  const output = '/fixtures/outputs/proposed.patch';
  const directory = '/fixtures/project';

  rpcTransport.reply('dialogCreatePatchBrowseFile', output);
  await act(async () => {
    fireEvent.click(fileButton);
  });
  expect([file.value, base.value]).toEqual([output, '']);
  expect(rpcTransport.last('dialogCreatePatchBrowseFile')?.args).toEqual(['local-patch', { path: '' }]);
  rpcTransport.reply('dialogCreatePatchBrowseFile', null);
  await act(async () => {
    fireEvent.click(fileButton);
  });
  expect([file.value, base.value]).toEqual([output, '']);
  expect(rpcTransport.last('dialogCreatePatchBrowseFile')?.args).toEqual(['local-patch', { path: output }]);

  rpcTransport.reply('dialogCreatePatchBrowseDir', directory);
  await act(async () => {
    fireEvent.click(baseButton);
  });
  expect([file.value, base.value]).toEqual([output, directory]);
  expect(rpcTransport.last('dialogCreatePatchBrowseDir')?.args).toEqual(['local-patch']);
  rpcTransport.reply('dialogCreatePatchBrowseDir', null);
  await act(async () => {
    fireEvent.click(baseButton);
  });
  expect([file.value, base.value]).toEqual([output, directory]);
  await act(async () => {
    fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
  });
  expect(rpcTransport.callsOf('dialogSubmit')).toHaveLength(0);
  expect(rpcTransport.last('dialogCancel')?.args).toEqual(['local-patch']);
});
