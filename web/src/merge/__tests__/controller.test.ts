// Imperative merge window (web/src/merge/controller.ts) on a faked WASM bridge: the model booted
// from the three revisions, accepting a side (left / right / both), resetting and marking all
// resolved, undo restoring text and resolution flags together, and the presentation gating of
// Resolve / Apply Non-Conflicting Changes.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ChangeState, IgnorePolicy, MergeChange, MergeInit, MergeSettings, ThreeSide } from '../../types/bindings';
import { installDomShims } from '../../test/dom';
import type { CommandResult, CreateModelResult, MergeCommand, MergeSnapshot, MergeSides } from '../wasmBridge';
import { MergeController } from '../controller';

installDomShims();

// ---------------------------------------------------------------- fake merge engine
//
// One change per differing line; the result starts at the base text. Accepting a side rewrites the
// line of that change, "accept both" (Ctrl+click) resolves it, and undo/redo is CodeMirror's own
// history over the text + the model field.

interface FakeModel {
  sides: MergeSides;
  changes: MergeChange[];
  lines: string[];
  states: ChangeState[];
}

const createModel = (base: string, left: string, right: string): FakeModel => {
  const b = base.split('\n');
  const l = left.split('\n');
  const r = right.split('\n');
  const changes: MergeChange[] = [];
  const states: ChangeState[] = [];
  for (let i = 0; i < b.length; i++) {
    if (l[i] === b[i] && r[i] === b[i]) continue;
    const index = changes.length;
    const conflict = l[i] !== b[i] && r[i] !== b[i] && l[i] !== r[i];
    changes.push({
      index,
      base: [i, i + 1],
      left: [i, i + 1],
      right: [i, i + 1],
      kind: conflict ? 'conflict' : 'modified',
      leftChange: l[i] !== b[i],
      rightChange: r[i] !== b[i],
      canResolve: conflict,
    });
    states.push({ start: i, end: i + 1, resolvedLeft: false, resolvedRight: false, oneside: false });
  }
  return { sides: { base: b, left: l, right: r }, changes, lines: b.slice(), states };
};

const runFakeCommand = (snapshot: MergeSnapshot, cmd: MergeCommand): CommandResult => {
  const lines = snapshot.lines.slice();
  const states = snapshot.states.map((s) => ({ ...s }));
  const edits: CommandResult['edits'] = [];
  const change = (index: number) => snapshot.changes.find((c) => c.index === index)!;
  const put = (index: number, side: 'left' | 'right' | 'base') => {
    const c = change(index);
    const st = states[index];
    const text = snapshot.sides[side].slice(c[side][0], c[side][1]);
    edits.push({ start: st.start, end: st.end, lines: text });
    lines.splice(st.start, st.end - st.start, ...text);
    states[index].end = st.start + text.length;
  };
  const resolveBoth = (index: number) => {
    states[index].resolvedLeft = true;
    states[index].resolvedRight = true;
  };
  switch (cmd.kind) {
    case 'replaceChange': {
      put(cmd.index, cmd.side);
      if (cmd.append) resolveBoth(cmd.index);
      else if (cmd.side === 'left') states[cmd.index].resolvedLeft = true;
      else states[cmd.index].resolvedRight = true;
      break;
    }
    case 'ignoreChange':
      if (cmd.side === 'left') states[cmd.index].resolvedLeft = true;
      else states[cmd.index].resolvedRight = true;
      break;
    case 'acceptSide':
      for (const c of snapshot.changes) {
        put(c.index, cmd.side);
        resolveBoth(c.index);
      }
      break;
    case 'resolveChangeAuto':
    case 'markResolved':
      resolveBoth(cmd.index);
      break;
    case 'markAllResolved':
      snapshot.changes.forEach((c) => resolveBoth(c.index));
      break;
    case 'resolveAllAuto':
      snapshot.changes.forEach((c) => resolveBoth(c.index));
      break;
    case 'resetAll':
      for (const c of [...snapshot.changes].reverse()) put(c.index, 'base');
      for (const st of states) {
        st.resolvedLeft = false;
        st.resolvedRight = false;
        st.oneside = false;
      }
      break;
    case 'resetChange':
      put(cmd.index, 'base');
      states[cmd.index].resolvedLeft = false;
      states[cmd.index].resolvedRight = false;
      break;
    case 'applyNonConflicted':
      for (const c of snapshot.changes) {
        if (c.kind === 'conflict') continue;
        put(c.index, cmd.side === 'right' ? 'right' : 'left');
        resolveBoth(c.index);
      }
      break;
    default:
      break;
  }
  const resolvedCount = states.filter((s) => s.resolvedLeft && s.resolvedRight).length;
  return { edits, lines, states, contentModified: false, resolvedCount };
};

const engine = vi.hoisted(() => ({
  createMergeModel: vi.fn(),
  runMergeCommand: vi.fn(),
  applyUserEdits: vi.fn(),
  computeInnerDifferences: vi.fn(),
}));

vi.mock('../wasmBridge', () => ({
  createMergeModel: (base: string, left: string, right: string, ignore: IgnorePolicy) =>
    engine.createMergeModel(base, left, right, ignore),
  runMergeCommand: (snapshot: MergeSnapshot, cmd: MergeCommand) => engine.runMergeCommand(snapshot, cmd),
  applyUserEdits: (changes: MergeChange[], sides: MergeSides, states: ChangeState[]) =>
    engine.applyUserEdits(changes, sides, states),
  computeInnerDifferences: () => engine.computeInnerDifferences(),
}));

// ---------------------------------------------------------------- fixtures

const BASE = 'header\nvalue = base\ntail\nfooter';
const LEFT = 'header\nvalue = left\ntail\nleft footer';
const RIGHT = 'header\nvalue = right\ntail\nright footer';

const settings = (patch: Partial<MergeSettings> = {}): MergeSettings => ({
  highlight: 'lines',
  ignore: 'none' as IgnorePolicy,
  syncScroll: false,
  autoApply: false,
  collapseUnchanged: false,
  ...patch,
});

const init = (patch: Partial<MergeInit> = {}): MergeInit => ({
  path: 'src/conflict.ts',
  fileName: 'conflict.ts',
  titles: { left: [{ text: 'Yours' }], result: [{ text: 'Result' }], right: [{ text: 'Theirs' }] },
  base: BASE,
  left: LEFT,
  right: RIGHT,
  settings: settings(),
  contextLines: 1,
  iterative: false,
  ...patch,
});

interface Hosts {
  hosts: Record<'left' | 'result' | 'right', HTMLElement>;
  dividers: [SVGSVGElement, SVGSVGElement];
  root: HTMLElement;
}

/** Mounts the three editor hosts the way <MergeWindow> lays them out (two wrapper levels). */
const buildHosts = (): Hosts => {
  const root = document.createElement('div');
  root.className = 'merge-root';
  document.body.appendChild(root);
  const pane = (name: 'left' | 'result' | 'right') => {
    const outer = document.createElement('div');
    const inner = document.createElement('div');
    root.appendChild(outer);
    outer.appendChild(inner);
    outer.className = `merge-${name}`;
    return inner;
  };
  const hosts = { left: pane('left'), result: pane('result'), right: pane('right') };
  const dividers: [SVGSVGElement, SVGSVGElement] = [
    document.createElementNS('http://www.w3.org/2000/svg', 'svg'),
    document.createElementNS('http://www.w3.org/2000/svg', 'svg'),
  ];
  return { hosts, dividers, root };
};

let controller: MergeController | undefined;
let mounted: Hosts | undefined;

const mountController = (patch: Partial<MergeInit> = {}, s: Partial<MergeSettings> = {}) => {
  const model = createModel(patch.base ?? BASE, patch.left ?? LEFT, patch.right ?? RIGHT);
  engine.createMergeModel.mockReturnValue({
    ...model,
    crlf: false,
    contentModified: false,
  } satisfies CreateModelResult);
  engine.runMergeCommand.mockImplementation(runFakeCommand);
  engine.applyUserEdits.mockImplementation((_c, _s, states: ChangeState[]) => states);
  controller = new MergeController(init({ ...patch, settings: settings(s) }), settings(s), false);
  mounted = buildHosts();
  controller.mount(mounted.hosts, mounted.dividers);
  return controller;
};

beforeEach(() => {
  engine.createMergeModel.mockReset();
  engine.runMergeCommand.mockReset();
  engine.applyUserEdits.mockReset();
});

afterEach(() => {
  controller?.destroy();
  controller = undefined;
  mounted?.root.remove();
  mounted = undefined;
});

describe('MergeController: boot', () => {
  it('splits the three revisions and counts the unresolved changes', () => {
    const c = mountController();
    expect(engine.createMergeModel).toHaveBeenCalledWith(BASE, LEFT, RIGHT, 'none');
    expect(c.sides.left).toEqual(LEFT.split('\n'));
    expect(c.changes).toHaveLength(2);
    expect(c.stats).toEqual({ changes: 0, conflicts: 2 });
    expect(c.resultLines()).toEqual(BASE.split('\n'));
    expect(c.contentModified).toBe(false);
  });

  it('mounts the three editors with the left / base / right text', () => {
    mountController();
    const { hosts } = mounted!;
    expect(hosts.left.querySelectorAll('.cm-line').length).toBeGreaterThan(0);
    expect(hosts.result.querySelectorAll('.cm-line').length).toBe(4);
    expect(hosts.right.querySelectorAll('.cm-line').length).toBe(4);
    expect(hosts.left.textContent).toContain('value = left');
    expect(hosts.right.textContent).toContain('value = right');
  });

  it('notifies the listeners when a merge command changes the result', () => {
    const c = mountController();
    const listener = vi.fn();
    c.onChange(listener);
    c.acceptSide('left');
    expect(listener).toHaveBeenCalled();
  });
});

describe('MergeController: accepting sides', () => {
  it('applies one side of a conflict and resolves it when both sides were applied', () => {
    const c = mountController();
    c.apply(0, 'left');
    expect(c.resultLines()[1]).toBe('value = left');
    // Only one side was applied: the conflict is not resolved yet.
    expect(c.stats).toEqual({ changes: 0, conflicts: 2 });
    c.apply(0, 'right');
    expect(c.stats).toEqual({ changes: 0, conflicts: 1 });
  });

  it('Ctrl+click (append) resolves the conflict in one step', () => {
    const c = mountController();
    c.apply(0, 'left', true);
    expect(c.resultLines()[1]).toBe('value = left');
    expect(c.stats).toEqual({ changes: 0, conflicts: 1 });
  });

  it('accepts the whole left side', () => {
    const c = mountController();
    c.acceptSide('left');
    expect(c.resultLines()).toEqual(LEFT.split('\n'));
    expect(c.stats).toEqual({ changes: 0, conflicts: 0 });
  });

  it('accepts the whole right side', () => {
    const c = mountController();
    c.acceptSide('right');
    expect(c.resultLines()).toEqual(RIGHT.split('\n'));
    expect(c.stats).toEqual({ changes: 0, conflicts: 0 });
  });

  it('reverts the whole merge with Revert Conflict Resolution', () => {
    const c = mountController();
    c.acceptSide('left');
    c.revertAll();
    expect(c.resultLines()).toEqual(BASE.split('\n'));
    expect(c.stats).toEqual({ changes: 0, conflicts: 2 });
  });

  it('marks every change resolved without touching the text', () => {
    const c = mountController();
    c.markAllResolved();
    expect(c.resultLines()).toEqual(BASE.split('\n'));
    expect(c.stats).toEqual({ changes: 0, conflicts: 0 });
  });
});

describe('MergeController: undo / redo', () => {
  it('restores the text and the resolution flags together', () => {
    const c = mountController();
    c.acceptSide('left');
    expect(c.resultLines()).toEqual(LEFT.split('\n'));
    expect(c.stats.conflicts).toBe(0);

    c.undo();
    expect(c.resultLines()).toEqual(BASE.split('\n'));
    expect(c.stats).toEqual({ changes: 0, conflicts: 2 });

    c.redo();
    expect(c.resultLines()).toEqual(LEFT.split('\n'));
    expect(c.stats.conflicts).toBe(0);
  });

  it('undoes one conflict at a time', () => {
    const c = mountController();
    c.apply(0, 'left', true);
    c.apply(1, 'right', true);
    expect(c.stats.conflicts).toBe(0);
    c.undo();
    expect(c.stats.conflicts).toBe(1);
    expect(c.resultLines()[3]).toBe('footer');
    expect(c.resultLines()[1]).toBe('value = left');
  });
});

describe('MergeController: presentation gating', () => {
  it('offers Resolve after the conflict was reset, and not for a resolved one', () => {
    const c = mountController();
    expect(c.canResolveAutomatically(0, 'base')).toBe(true);
    c.apply(0, 'left', true);
    expect(c.canResolveAutomatically(0, 'base')).toBe(false);
    expect(c.hasResolvable()).toBe(true);
  });

  it('resolves the simple conflicts and reports the remaining ones', () => {
    const c = mountController();
    c.resolveSimpleConflicts();
    expect(c.stats).toEqual({ changes: 0, conflicts: 0 });
  });

  it('applies the non-conflicting changes only', () => {
    const c = mountController();
    c.applyNonConflicting('left');
    // Both changes here are conflicts, so nothing is applied.
    expect(c.resultLines()).toEqual(BASE.split('\n'));
    expect(c.hasNonConflicting('left')).toBe(false);
  });

  it('navigates to the first unresolved conflict', () => {
    const c = mountController();
    expect(c.firstUnresolved()).toBe(0);
    c.apply(0, 'left', true);
    expect(c.firstUnresolved()).toBe(1);
    c.apply(1, 'right', true);
    expect(c.firstUnresolved()).toBe(-1);
    expect(c.canNavigate(-1)).toBe(false);
    expect(c.canNavigate(1)).toBe(false);
  });

  it('restarts the merge with new settings', () => {
    const c = mountController();
    c.apply(0, 'left', true);
    expect(c.stats.conflicts).toBe(1);
    c.restart(settings({ ignore: 'whitespace' }));
    expect(engine.createMergeModel).toHaveBeenLastCalledWith(BASE, LEFT, RIGHT, 'whitespace');
    expect(c.stats).toEqual({ changes: 0, conflicts: 2 });
  });

  it('exposes the sides for the "three side" actions', () => {
    const c = mountController();
    const side: ThreeSide = 'left';
    expect(c.hasNonConflicting(side)).toBe(false);
    expect(c.stats.conflicts).toBe(2);
  });
});
