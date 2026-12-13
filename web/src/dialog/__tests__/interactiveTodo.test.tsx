import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/preact';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import { deferred, rpcTransport } from '../../test/rpcMock';
import type { Change } from '../../types/bindings';
import type { InteractiveRebaseProps } from '../dialogs/ops/interactiveRebase';
import '../dialogs/ops/interactiveRebase';
import { getDialog } from '../registry';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

installDomShims();

const root = '/b/project';
const commits = ['oldest', 'middle', 'tip'].map((subject, i) => ({
  hash: String(i + 1).repeat(40),
  subject,
  body: subject + '\n\nBody ' + i,
  author: 'Author ' + i,
  date: 1_700_000_000 + i,
}));
const [a, b, c] = commits;

function open() {
  const Dialog = getDialog('ops.interactiveRebase')!;
  const submit = vi.fn(async (_: unknown) => undefined);
  const props: InteractiveRebaseProps = { root, base: '9'.repeat(40), commits };
  render(<Dialog props={props} dialogId="rebase-b" submit={submit} cancel={vi.fn()} />);
  return submit;
}

const rows = () => [...document.querySelectorAll<HTMLElement>('.irebase-row')];
const table = () => document.querySelector<HTMLElement>('.irebase-table')!;
const order = () => rows().map((row) => row.querySelector('.subject')?.textContent);
const toolbar = (label: string) =>
  document.querySelector<HTMLButtonElement>('.irebase-toolbar [data-tip="' + label + '"]')!;
const start = () => fireEvent.click(screen.getByRole('button', { name: 'Start Rebasing' }));
const entry = ({ hash, subject }: typeof a, action = 'pick', message?: string) => ({
  hash,
  subject,
  action,
  ...(message === undefined ? {} : { message }),
});
const area = () => document.querySelector<HTMLTextAreaElement>('.irebase-reword-area')!;

async function fixup(disabled = false) {
  fireEvent.click(document.querySelector('.irebase-toolbar .btn-split button:last-child')!);
  const item = await screen.findByRole('menuitem', { name: /Fixup/ });
  expect(item.getAttribute('aria-disabled')).toBe(disabled ? 'true' : null);
  fireEvent.click(item);
}

beforeEach(() => {
  rpcTransport.reset();
  rpcTransport.replies({ dialogRebaseCommitChanges: [], dialogRebaseShowDiff: undefined });
});
afterEach(() => {
  closePopup();
  cleanup();
});

it('C13.36/.47 binds the details and opened rename to the clicked commit, never a previous row while loading', async () => {
  const tip: Change = { root, path: 'tip.txt', status: 'M' };
  const rename: Change = { root, path: 'src/new.txt', oldPath: 'src/old.txt', status: 'R' };
  const loading = deferred<Change[]>();
  rpcTransport.reply('dialogRebaseCommitChanges', ({ hashes }: { hashes: string[] }) =>
    hashes[0] === c.hash ? [tip] : loading.promise,
  );
  const submit = open();
  const first = await screen.findByText('tip.txt');
  fireEvent.dblClick(first);
  fireEvent.mouseDown(rows()[1]);
  const details = document.querySelector('.details-pane')!;
  for (const text of [b.subject, 'Body 1', b.hash.slice(0, 8), b.author]) expect(details.textContent).toContain(text);
  expect(rows().map((row) => row.classList.contains('selected'))).toEqual([false, true, false]);
  await waitFor(() =>
    expect(rpcTransport.callsOf('dialogRebaseCommitChanges').map((call) => call.args)).toEqual([
      ['rebase-b', { root, hashes: [c.hash] }],
      ['rebase-b', { root, hashes: [b.hash] }],
    ]),
  );
  expect(screen.queryByText('tip.txt')).toBeNull();
  await act(async () => loading.resolve([rename]));
  fireEvent.dblClick(await screen.findByText('new.txt'));
  expect(rpcTransport.callsOf('dialogRebaseShowDiff').map((call) => call.args)).toEqual([
    ['rebase-b', { hash: c.hash, change: tip }],
    ['rebase-b', { hash: b.hash, change: rename }],
  ]);
  expect(submit).not.toHaveBeenCalled();
});

it.each([
  ['C13.37', 'Up', false],
  ['C13.38', 'Down', false],
  ['C13.39', 'Up', true],
  ['C13.39', 'Down', true],
] as const)('%s moves one row %s, retaining its identity at the boundary (keyboard %s)', (_id, direction, keyboard) => {
  const submit = open();
  fireEvent.mouseDown(rows()[1]);
  table().focus();
  const move = () =>
    keyboard
      ? fireEvent.keyDown(document.activeElement!, { key: 'Arrow' + direction, altKey: true })
      : fireEvent.click(toolbar('Move ' + direction));
  const todo = direction === 'Up' ? [a, c, b] : [b, a, c];
  for (let i = 0; i < 2; i++) {
    move();
    expect(order()).toEqual([...todo].reverse().map((commit) => commit.subject));
    expect(document.querySelector('.irebase-row.selected .subject')?.textContent).toBe(b.subject);
    expect(screen.getByText('Reset')).toBeTruthy();
  }
  start();
  expect(submit).toHaveBeenCalledExactlyOnceWith({ entries: todo.map((commit) => entry(commit)) });
});

it('C13.39 moves the selected contiguous block intact, refusing a partial move past the boundary', () => {
  const submit = open();
  fireEvent.mouseDown(rows()[1]);
  fireEvent.mouseDown(rows()[2], { shiftKey: true });
  table().focus();
  for (let i = 0; i < 2; i++) {
    fireEvent.keyDown(document.activeElement!, { key: 'ArrowUp', altKey: true });
    expect(order()).toEqual([b.subject, a.subject, c.subject]);
    expect(rows().map((row) => row.classList.contains('selected'))).toEqual([true, true, false]);
  }
  start();
  expect(submit).toHaveBeenCalledExactlyOnceWith({ entries: [entry(c), entry(a), entry(b)] });
});

it.each([
  ['C13.40', 'Pick', 'pick'],
  ['C13.41', 'Stop to Edit', 'edit'],
  ['C13.45', 'Drop', 'drop'],
])('%s toolbar %s writes only the exact selected SHA', (_id, label, action) => {
  const submit = open();
  fireEvent.mouseDown(rows()[1]);
  if (action === 'pick') {
    fireEvent.click(toolbar('Drop'));
    expect(rows()[1].classList.contains('drop')).toBe(true);
  }
  fireEvent.click(toolbar(label));
  expect(rows()[1].classList.contains(action)).toBe(true);
  start();
  expect(submit).toHaveBeenCalledExactlyOnceWith({ entries: [entry(a), entry(b, action), entry(c)] });
});

it('C13.45 refuses an all-Drop plan from the toolbar', () => {
  const submit = open();
  fireEvent.mouseDown(rows()[2], { shiftKey: true });
  fireEvent.click(toolbar('Drop'));
  expect(rows().every((row) => row.classList.contains('drop'))).toBe(true);
  start();
  expect(screen.getByText('Cannot drop all commits')).toBeTruthy();
  expect(submit).not.toHaveBeenCalled();
});

it.each(['toolbar', 'context'])(
  'C13.42 %s Reword retains an explicit multiline message for the clicked row',
  async (via) => {
    const submit = open();
    fireEvent.mouseDown(rows()[1], { button: via === 'toolbar' ? 0 : 2 });
    if (via === 'context') {
      fireEvent.contextMenu(rows()[1]);
      fireEvent.click(await screen.findByRole('menuitem', { name: /Reword/ }));
    } else fireEvent.click(toolbar('Reword'));
    expect(area().value).toBe(b.body);
    const message = 'Reviewed\n\nDetails';
    fireEvent.input(area(), { target: { value: message } });
    fireEvent.keyDown(area(), { ctrlKey: true, key: 'Enter' });
    expect(document.querySelector('.details-pane')?.textContent).toContain('Details');
    start();
    expect(submit).toHaveBeenCalledExactlyOnceWith({ entries: [entry(a), entry(b, 'reword', message), entry(c)] });
  },
);

it('C13.43 Squash combines messages into the older row, preserving the newer action and tip', () => {
  const submit = open();
  fireEvent.mouseDown(rows()[1]);
  fireEvent.click(toolbar('Squash'));
  expect(area().value).toBe(a.body + '\n\n\n' + b.body);
  const message = 'Combined\n\nRetain both details';
  fireEvent.input(area(), { target: { value: message } });
  fireEvent.keyDown(area(), { ctrlKey: true, key: 'Enter' });
  start();
  expect(submit).toHaveBeenCalledExactlyOnceWith({
    entries: [entry(a, 'pick', message), entry(b, 'squash'), entry(c)],
  });
});

it('C13.44 Fixup from the Squash dropdown uses the selected SHA and does not rewrite its parent message', async () => {
  const submit = open();
  fireEvent.mouseDown(rows()[1]);
  await fixup();
  expect(area()).toBeNull();
  start();
  expect(submit).toHaveBeenCalledExactlyOnceWith({ entries: [entry(a), entry(b, 'fixup'), entry(c)] });
});

it.each(['Squash', 'Fixup'])('C13.43/.44 refuses %s on the oldest row before submission', async (action) => {
  const submit = open();
  fireEvent.mouseDown(rows()[2]);
  if (action === 'Squash') {
    expect(toolbar(action).disabled).toBe(true);
    fireEvent.click(toolbar(action));
  } else await fixup(true);
  expect(area()).toBeNull();
  expect(screen.queryByText('Reset')).toBeNull();
  expect(rows().every((row) => row.classList.contains('pick'))).toBe(true);
  expect(submit).not.toHaveBeenCalled();
});

it('C13.44/.45 rejects a Fixup that becomes the first retained commit after dropping its parent', async () => {
  const submit = open();
  fireEvent.mouseDown(rows()[1]);
  await fixup();
  fireEvent.mouseDown(rows()[2]);
  fireEvent.click(toolbar('Drop'));
  start();
  expect(submit).not.toHaveBeenCalled();
  expect(screen.getByText('Cannot squash or fixup the first commit')).toBeTruthy();
});

it('C13.43/.45 keeps the combined message on the previous retained commit, not the dropped one', () => {
  const submit = open();
  fireEvent.mouseDown(rows()[1]);
  fireEvent.click(toolbar('Drop'));
  fireEvent.mouseDown(rows()[0]);
  fireEvent.click(toolbar('Squash'));
  expect(area().value).toBe(a.body + '\n\n\n' + c.body);
  const message = 'Keep only oldest and tip';
  fireEvent.input(area(), { target: { value: message } });
  fireEvent.keyDown(area(), { ctrlKey: true, key: 'Enter' });
  start();
  expect(submit).toHaveBeenCalledExactlyOnceWith({
    entries: [entry(a, 'pick', message), entry(b, 'drop'), entry(c, 'squash')],
  });
});

it('C13.42 context-only Reword targets the clicked row even without a preceding mousedown', async () => {
  const submit = open();
  fireEvent.contextMenu(rows()[1]);
  fireEvent.click(await screen.findByRole('menuitem', { name: /Reword/ }));
  expect(area().value).toBe(b.body);
  expect(document.querySelector('.irebase-row.selected input.reword')).toBeTruthy();
  fireEvent.input(area(), { target: { value: 'Middle rewrite' } });
  fireEvent.keyDown(area(), { ctrlKey: true, key: 'Enter' });
  start();
  expect(submit).toHaveBeenCalledExactlyOnceWith({
    entries: [entry(a), entry(b, 'reword', 'Middle rewrite'), entry(c)],
  });
});

it.each([true, false])(
  'C13.42/.44 Fixup discards the Reword override instead of amending its parent (applied: %s)',
  async (applied) => {
    const submit = open();
    fireEvent.mouseDown(rows()[1]);
    fireEvent.click(toolbar('Reword'));
    fireEvent.input(area(), { target: { value: 'Not the parent message' } });
    if (applied) fireEvent.keyDown(area(), { ctrlKey: true, key: 'Enter' });
    await fixup();
    start();
    expect(submit).toHaveBeenCalledExactlyOnceWith({ entries: [entry(a), entry(b, 'fixup'), entry(c)] });
  },
);

it('C13.36/.47 remounting for a same-named repository never displays a late file from the former root', async () => {
  const old = deferred<Change[]>();
  const former = '/a/project';
  rpcTransport.reply('dialogRebaseCommitChanges', ({ root: repo }: { root: string }) =>
    repo === former ? old.promise : [{ root, path: 'target.txt', status: 'M' }],
  );
  const Dialog = getDialog('ops.interactiveRebase')!;
  const submit = vi.fn(async (_: unknown) => undefined);
  const dialog = (repo: string, id: string) => (
    <Dialog
      props={{ root: repo, base: (repo === former ? '8' : '9').repeat(40), commits }}
      dialogId={id}
      submit={submit}
      cancel={vi.fn()}
    />
  );
  const view = render(dialog(former, 'rebase-a'));
  await waitFor(() => expect(rpcTransport.callsOf('dialogRebaseCommitChanges')).toHaveLength(1));
  view.rerender(dialog(root, 'rebase-b'));
  await screen.findByText('target.txt');
  await act(async () => old.resolve([{ root: former, path: 'other.txt', status: 'M' }]));
  expect(screen.queryByText('other.txt')).toBeNull();
  fireEvent.dblClick(screen.getByText('target.txt'));
  expect(rpcTransport.callsOf('dialogRebaseCommitChanges').map((call) => call.args)).toEqual([
    ['rebase-a', { root: former, hashes: [c.hash] }],
    ['rebase-b', { root, hashes: [c.hash] }],
  ]);
  expect(rpcTransport.callsOf('dialogRebaseShowDiff').map((call) => call.args)).toEqual([
    ['rebase-b', { hash: c.hash, change: { root, path: 'target.txt', status: 'M' } }],
  ]);
  expect(submit).not.toHaveBeenCalled();
});

it('C13.43 combines a non-contiguous selection into its oldest selected row without folding in the gap', () => {
  const submit = open();
  fireEvent.mouseDown(rows()[2], { metaKey: true });
  fireEvent.click(toolbar('Squash'));
  expect(area().value).toBe(a.body + '\n\n\n' + c.body);
  fireEvent.input(area(), { target: { value: 'Joined' } });
  fireEvent.keyDown(area(), { ctrlKey: true, key: 'Enter' });
  start();
  expect(submit).toHaveBeenCalledExactlyOnceWith({
    entries: [entry(a, 'pick', 'Joined'), entry(c, 'squash'), entry(b)],
  });
});
