// Branches popup content (web/src/commit/branchesPopupContent.tsx): subscribes to
// `branchesFetchingEvent` so the Fetch button transitions to `Fetching…` while a fetch runs and
// restores once finished, cleaning up both event listeners on unmount.

import { act, cleanup, fireEvent, render, waitFor } from '@testing-library/preact';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { BranchesState } from '../../types/bindings';
import { installDomShims } from '../../test/dom';
import { rpcTransport } from '../../test/rpcMock';
import { BranchesPopupContent } from '../branchesPopupContent';

vi.mock('../../lib/rpc', async () => (await import('../../test/rpcMock')).rpcModule());

installDomShims();

const branchesState = (patch: Partial<BranchesState> = {}): BranchesState => ({
  mac: true,
  repos: [
    {
      root: '/repo',
      name: 'rebased',
      branch: 'main',
      operation: 'none',
      recent: [],
      refs: [{ name: 'main', fullName: 'refs/heads/main', type: 'local' }],
    },
  ],
  sync: false,
  common: [],
  top: [],
  settings: {
    groupByDirectory: false,
    groupByRepository: false,
    showRecent: true,
    showTags: true,
    searchActions: true,
    syncControl: false,
  },
  fetching: false,
  ...patch,
});

beforeEach(() => {
  rpcTransport.reset();
  rpcTransport.reply('branchesReady', branchesState());
  rpcTransport.reply('branchesFetch', null);
});

afterEach(() => {
  cleanup();
});

describe('BranchesPopupContent: fetch indicator', () => {
  it('shows Fetching… on branchesFetchingEvent(true) and restores Fetch on (false)', async () => {
    const { container, unmount } = render(<BranchesPopupContent autoFocus={false} />);

    await waitFor(() => {
      expect(container.querySelector('[data-tip="Fetch"]')).toBeTruthy();
    });
    expect(container.querySelector('.branches-fetching')).toBeNull();
    expect(rpcTransport.listenerCount('events', 'branchesStateEvent')).toBe(1);
    expect(rpcTransport.listenerCount('events', 'branchesFetchingEvent')).toBe(1);

    await act(async () => {
      fireEvent.click(container.querySelector('[data-tip="Fetch"]')!);
    });
    expect(rpcTransport.callsOf('branchesFetch')).toHaveLength(1);

    await act(async () => {
      rpcTransport.emitEvent('branchesFetchingEvent', { fetching: true });
    });
    expect(container.querySelector('.branches-fetching')?.getAttribute('data-tip')).toBe('Fetching…');
    expect(container.querySelector('[data-tip="Fetch"]')).toBeNull();

    // A state snapshot with fetching=false must not drop the active spinner until fetching finishes.
    await act(async () => {
      rpcTransport.emitEvent('branchesStateEvent', { state: branchesState({ fetching: false }) });
    });
    expect(container.querySelector('.branches-fetching')).toBeTruthy();

    await act(async () => {
      rpcTransport.emitEvent('branchesFetchingEvent', { fetching: false });
    });
    expect(container.querySelector('.branches-fetching')).toBeNull();
    expect(container.querySelector('[data-tip="Fetch"]')).toBeTruthy();

    unmount();
    expect(rpcTransport.listenerCount('events', 'branchesStateEvent')).toBe(0);
    expect(rpcTransport.listenerCount('events', 'branchesFetchingEvent')).toBe(0);
  });
});
