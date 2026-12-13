import { act, cleanup, fireEvent, render, screen } from '@testing-library/preact';
import { afterEach, expect, it, vi } from 'vitest';
import { closePopup } from '../../lib/menu';
import { installDomShims } from '../../test/dom';
import { DialogView } from '../frame';
import '../dialogs/ops/mergeRebase';
import '../dialogs/ops/simple';

installDomShims();
afterEach(() => {
  closePopup();
  cleanup();
});

const root = '/B/project';
const click = async (name: string) => {
  await act(async () => {
    fireEvent.click(screen.getByRole('button', { name }));
  });
};

it.each(['Soft', 'Mixed', 'Hard', 'Keep'])(
  'C13.21 shows the checkout, commits only the typed target and %s mode',
  async (mode) => {
    const submit = vi.fn(async (_value: unknown) => undefined);
    render(
      <DialogView
        kind="ops.reset"
        dialogId="reset-b"
        props={{ root, branch: 'topic', editable: true, commits: [] }}
        onSubmit={submit}
        onCancel={vi.fn()}
      />,
    );
    expect(screen.getByText(root)).toBeTruthy();
    expect(screen.getByText('topic')).toBeTruthy();
    const input = screen.getByRole('textbox');
    expect(input).toHaveProperty('value', 'HEAD');
    expect(screen.getByRole('radio', { name: 'Mixed' })).toHaveProperty('checked', true);
    fireEvent.input(input, { target: { value: '  ' } });
    fireEvent.click(screen.getByRole('radio', { name: mode }));
    const action = mode === 'Hard' ? 'Hard Reset' : 'Reset';
    expect(screen.getByRole('button', { name: action })).toHaveProperty('disabled', true);
    fireEvent.keyDown(input, { key: 'Enter' });
    const target = 'bc'.repeat(20);
    fireEvent.input(input, { target: { value: target } });
    expect(input).toHaveProperty('value', target);
    expect(screen.getByRole('radio', { name: mode })).toHaveProperty('checked', true);
    if (mode === 'Hard') fireEvent.keyDown(input, { key: 'Enter' });
    expect(submit).not.toHaveBeenCalled();
    await click(action);
    expect(submit.mock.calls).toEqual([[{ target, mode: mode.toLowerCase() }]]);
  },
);

const head = 'refs/heads/topic';
function openHistory(kind: 'merge' | 'rebase') {
  const submit = vi.fn(async (_value: unknown) => undefined);
  const refs = { [root]: [{ value: head }] };
  const props = {
    root,
    repos: [{ root, name: 'project', branch: 'main' }],
    branches: refs,
    refs,
    locals: refs,
    initialBranch: head,
    initialUpstream: head,
  };
  render(<DialogView kind={'ops.' + kind} dialogId={kind + '-b'} props={props} onSubmit={submit} onCancel={vi.fn()} />);
  expect(screen.getByText(root)).toBeTruthy();
  return submit;
}

async function choose(flag: string, blocked: string[] = []) {
  fireEvent.click(screen.getByText('Modify options'));
  const row = async (label: string) =>
    (await screen.findByText(label, { selector: '.menu-text' })).closest('[role=menuitem]')!;
  for (const item of blocked) expect((await row(item)).getAttribute('aria-disabled')).toBe('true');
  const option = await row(flag);
  expect(option.getAttribute('aria-disabled')).toBeNull();
  fireEvent.click(option);
}

it.each([
  { flags: ['--no-ff', '-m', '--no-verify'], blocked: ['--squash', '--ff-only'] },
  { flags: ['--ff-only', '--allow-unrelated-histories'], blocked: ['--no-ff', '--no-commit', '-m', '--squash'] },
  { flags: ['--squash', '--no-commit'], blocked: ['--no-ff', '-m', '--ff-only'] },
  { flags: ['--no-commit', '--no-ff'], blocked: ['-m', '--ff-only'] },
])('C13.16 Merge combines only compatible options: $flags', async ({ flags, blocked }) => {
  const submit = openHistory('merge');
  for (const [i, flag] of flags.entries()) await choose(flag, i === 1 ? blocked : []);
  const message = flags.includes('-m') ? 'B merge' : '';
  if (message) fireEvent.input(screen.getByPlaceholderText('Commit message'), { target: { value: message } });
  if (flags.includes('--squash')) {
    expect(screen.getByRole('button', { name: 'Remove --squash' }).parentElement?.getAttribute('data-tip')).toMatch(
      /without committing/i,
    );
  }
  await click('Merge');
  const options = flags.map((flag) => (flag === '-m' ? 'commit-msg' : flag.slice(2)));
  expect(submit.mock.calls).toEqual([[{ root, branch: head, message, options }]]);
});

it('C13.29 interactive rebase excludes ordinary-only options and --root omits the displayed upstream', async () => {
  const submit = openHistory('rebase');
  await choose('--interactive');
  await choose('--root', [
    '--onto',
    '--update-refs',
    '--rebase-merges',
    '--keep-empty',
    'Select another branch to rebase',
  ]);
  expect(screen.queryByRole('textbox')).toBeNull();
  await click('Rebase');
  expect(submit.mock.calls).toEqual([[{ root, upstream: '', onto: '', branch: '', options: ['interactive', 'root'] }]]);
});

it('C13.29 ordinary rebase retains selected flags only and cannot accidentally turn interactive', async () => {
  const submit = openHistory('rebase');
  await choose('--keep-empty');
  await choose('--rebase-merges', ['--interactive']);
  await choose('--root', ['--interactive']);
  await choose('--update-refs', ['--interactive', '--onto']);
  await click('Remove --update-refs');
  await click('Rebase');
  expect(submit.mock.calls).toEqual([
    [{ root, upstream: '', onto: '', branch: '', options: ['keep-empty', 'rebase-merges', 'root'] }],
  ]);
});
