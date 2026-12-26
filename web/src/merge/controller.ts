// Imperative part of the merge window (MergeThreesideViewer), migrated from vendor
// `src/webview/merge/controller.ts` (Apache-2.0) onto the WASM bridge: three CodeMirror editors,
// the dividers with IntelliJ's curved connectors, gutter operations, folding of unchanged fragments,
// synchronized scrolling, navigation and the editor context menus.
//
// Merge semantics live in Rust (`rebased-merge-wasm`); every command below is one
// `runMergeCommand` call. The only TS-side re-derivation is `canResolveAutomatically` /
// `stats` / `isChangeRangeModified` — pure presentation gating for tooltips, button enablement
// and status labels; the Rust command handlers validate independently and stay authoritative.

import { defaultKeymap, history, historyKeymap, redo, undo } from '@codemirror/commands';
import { LanguageDescription } from '@codemirror/language';
import { languages } from '@codemirror/language-data';
import { Compartment, EditorState, type Extension, RangeSetBuilder, Text } from '@codemirror/state';
import {
  drawSelection,
  EditorView,
  gutter,
  gutterLineClass,
  GutterMarker,
  highlightActiveLine,
  highlightActiveLineGutter,
  keymap,
  lineNumbers,
} from '@codemirror/view';
import { editorTheme, syntaxTheme } from '../diff/cmTheme';
import { iconUrl } from '../lib/icons';
import { formatHint } from '../lib/keys';
import { t } from '../lib/l10n';
import type { MenuEntry } from '../lib/menu';
import type { ChangeState, MergeChange, MergeInit, MergeSettings, Side, ThreeSide } from '../types/bindings';
import type { InnerDifferences, MergeSides } from './wasmBridge';
import * as wasm from './wasmBridge';
import {
  buildDecorations,
  buildFolds,
  decorationField,
  type Fold,
  foldField,
  gutterClasses,
  gutterClassField,
  modelExtension,
  modelValue,
  type Operation,
  OperationsMarker,
  operationsField,
  type Region,
  runCommand,
  setDecorations,
  setFolds,
  setGutterClasses,
  setOperations,
} from './engine';

export type Pane = 'left' | 'result' | 'right';

const ICONS = {
  applyLeft: 'diff/arrowRight@14x14',
  appendLeft: 'diff/arrowRightDown@14x14',
  applyRight: 'diff/arrow@14x14',
  appendRight: 'diff/arrowLeftDown@14x14',
  ignore: 'diff/remove@14x14',
  resolve: 'diff/magicResolve@14x14',
};

// ---------------------------------------------------------------- change state helpers (shared with the engine field)

const isResolved = (s: ChangeState) => s.resolvedLeft && s.resolvedRight;
const isSideResolved = (s: ChangeState, side: Side) => (side === 'left' ? s.resolvedLeft : s.resolvedRight);
const isChange = (c: MergeChange, side: Side) => (side === 'left' ? c.leftChange : c.rightChange);

/** DiffUtil.getLinesContent: the lines of a range joined by newlines, without a trailing newline. */
const linesContent = (lines: string[], range: [number, number]) => lines.slice(range[0], range[1]).join('\n');

/**
 * The imperative merge window. The model (changes, sides, result lines, states) is owned by the WASM
 * module; the editor keeps the `ChangeState[]` in the `modelExtension` field so undo / redo restore
 * them atomically with the text.
 */
export class MergeController {
  private resultLocked = false;
  private clipboardEpoch = 0;
  private readonly resultReadOnly = new Compartment();

  setResultLocked(locked: boolean) {
    if (locked) this.clipboardEpoch++;
    this.resultLocked = locked;
    this.views.result.dispatch({
      effects: this.resultReadOnly.reconfigure(EditorState.readOnly.of(locked)),
    });
  }

  changes: MergeChange[] = [];
  readonly sides: MergeSides;
  views!: Record<Pane, EditorView>;
  private readonly syntax = new Compartment();
  private readonly lang = new Compartment();
  private readonly iconUrlDark = (icon: string) => iconUrl(icon, true);
  private readonly iconUrlLight = (icon: string) => iconUrl(icon, false);
  private readonly syncIgnore = new Set<Pane>();
  private syncFrame = 0;
  private frame = 0;
  private initFrame = 0;
  private goToFrame = 0;
  private leftScrollFrame = 0;
  private langGen = 0;
  private destroyed = false;
  private readonly pathPool: Record<Side, SVGPathElement[]> = { left: [], right: [] };
  private readonly listeners = new Set<() => void>();
  /** Folding groups the user expanded. */
  private expandedGroups = new Set<number>();
  private hosts!: Record<Pane, HTMLElement>;
  private dividers!: [SVGSVGElement, SVGSVGElement];
  private resizeObserver: ResizeObserver | undefined;
  /** Ctrl (Cmd) is held: gutter operations resolve the whole conflict (ModifierProvider). */
  ctrlPressed = false;
  readonly crlf: boolean;

  constructor(
    readonly init: MergeInit,
    public settings: MergeSettings,
    private dark: boolean,
  ) {
    // The Rust side splits the three revisions itself (CRLF preserved): the TS reference's
    // splitText / MergeModel.create is one createMergeModel call.
    const m = wasm.createMergeModel(init.base, init.left, init.right, settings.ignore);
    this.sides = m.sides;
    this.crlf = m.crlf;
    this.changes = m.changes;
  }

  onChange(fn: () => void) {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  private emit() {
    this.listeners.forEach((f) => f());
  }

  mount(hosts: Record<Pane, HTMLElement>, dividers: [SVGSVGElement, SVGSVGElement], progress = this.init.progress) {
    this.hosts = hosts;
    this.dividers = dividers;
    const m = wasm.createMergeModel(this.init.base, this.init.left, this.init.right, this.settings.ignore);
    this.changes = m.changes;
    const startLines = progress ? progress.lines : m.lines;
    const startStates = progress && progress.states.length === m.states.length ? progress.states : m.states;
    const common = (pane: Pane, editable: boolean): Extension[] => [
      lineNumbers(),
      gutter({
        class: 'mg-ops-gutter',
        markers: (v) => v.state.field(operationsField),
        initialSpacer: () => new SpacerMarker(pane === 'result' ? 1 : 2),
      }),
      gutterLineClass.from(gutterClassField),
      highlightActiveLineGutter(),
      drawSelection(),
      highlightActiveLine(),
      editorTheme,
      this.syntax.of(syntaxTheme(this.dark)),
      this.lang.of([]),
      decorationField,
      gutterClassField,
      operationsField,
      foldField,
      // Side editors stay focusable (caret, selection, Copy) and only reject edits, like IntelliJ's viewers.
      editable ? this.resultReadOnly.of(EditorState.readOnly.of(this.resultLocked)) : EditorState.readOnly.of(true),
      EditorView.updateListener.of((u) => {
        if (u.geometryChanged || u.viewportChanged) this.schedule();
      }),
      EditorView.domEventHandlers({
        focusin: () => {
          if (pane !== 'result') this.clipboardEpoch++;
        },
      }),
      keymap.of(this.mergeKeymap(pane)),
    ];
    const doc = (lines: string[]) => Text.of(lines);
    this.views = {
      left: new EditorView({
        parent: hosts.left,
        state: EditorState.create({ doc: doc(this.sides.left), extensions: common('left', false) }),
      }),
      right: new EditorView({
        parent: hosts.right,
        state: EditorState.create({ doc: doc(this.sides.right), extensions: common('right', false) }),
      }),
      result: new EditorView({
        parent: hosts.result,
        state: EditorState.create({
          doc: doc(startLines),
          extensions: [
            modelExtension(
              this.changes,
              { states: startStates, contentModified: progress?.contentModified ?? false },
              this.sides,
            ),
            ...common('result', true),
            EditorState.transactionFilter.of((tr) => (this.resultLocked && tr.docChanged ? [] : tr)),
            history(),
            keymap.of([...defaultKeymap, ...historyKeymap]),
            EditorView.updateListener.of((u) => {
              // Navigation and reconfiguration can carry effects without changing the merge.
              const changed = u.docChanged || modelValue(u.startState) !== modelValue(u.state);
              if (changed || !u.startState.selection.eq(u.state.selection)) this.clipboardEpoch++;
              if (changed) {
                this.refresh();
                this.emit();
              }
            }),
          ],
        }),
      }),
    };
    for (const p of ['left', 'result', 'right'] as Pane[]) {
      this.views[p].scrollDOM.addEventListener('scroll', () => this.onScroll(p));
    }
    if (!this.resizeObserver) {
      this.resizeObserver = new ResizeObserver(() => {
        this.schedule();
        this.scheduleResetLeftScroll();
      });
      this.resizeObserver.observe(hosts.result.parentElement!.parentElement!);
    }
    if (this.settings.autoApply && !progress) this.applyNonConflicting('base', false);
    this.refresh();
    void this.loadLanguage();
    this.emit();
    this.initFrame = requestAnimationFrame(() => {
      this.initFrame = 0;
      if (this.destroyed || !this.views) return;
      this.resetLeftScroll();
      this.goTo(this.firstUnresolved(), false);
    });
  }

  private resetLeftScroll() {
    if (!this.views) return;
    const l = this.views.left.scrollDOM;
    l.scrollLeft = -(l.scrollWidth - l.clientWidth);
  }

  private scheduleResetLeftScroll() {
    if (this.leftScrollFrame) cancelAnimationFrame(this.leftScrollFrame);
    this.leftScrollFrame = requestAnimationFrame(() => {
      this.leftScrollFrame = 0;
      if (!this.destroyed) this.resetLeftScroll();
    });
  }

  private cancelFrames() {
    if (this.frame) cancelAnimationFrame(this.frame);
    if (this.syncFrame) cancelAnimationFrame(this.syncFrame);
    if (this.initFrame) cancelAnimationFrame(this.initFrame);
    if (this.goToFrame) cancelAnimationFrame(this.goToFrame);
    if (this.leftScrollFrame) cancelAnimationFrame(this.leftScrollFrame);
    this.frame = 0;
    this.syncFrame = 0;
    this.initFrame = 0;
    this.goToFrame = 0;
    this.leftScrollFrame = 0;
  }

  destroy() {
    this.destroyed = true;
    this.langGen++;
    this.cancelFrames();
    this.resizeObserver?.disconnect();
    this.resizeObserver = undefined;
    if (this.views) {
      for (const v of Object.values(this.views)) v.destroy();
    }
    this.pathPool.left.length = 0;
    this.pathPool.right.length = 0;
    this.listeners.clear();
  }

  private async loadLanguage() {
    const gen = ++this.langGen;
    const desc = LanguageDescription.matchFilename(languages, this.init.fileName);
    if (!desc) return;
    try {
      const support = await desc.load();
      if (this.destroyed || gen !== this.langGen || !this.views) return;
      for (const v of Object.values(this.views)) v.dispatch({ effects: this.lang.reconfigure(support) });
      this.scheduleResetLeftScroll();
    } catch {
      // Plain text.
    }
  }

  setDark(dark: boolean) {
    this.dark = dark;
    // A theme event can arrive before mount (boot is async); mount reconfigures with this.dark.
    if (!this.views) return;
    for (const v of Object.values(this.views)) v.dispatch({ effects: this.syntax.reconfigure(syntaxTheme(dark)) });
    this.refresh();
  }

  get states(): ChangeState[] {
    return modelValue(this.views.result.state).states;
  }

  /** Unresolved non-conflict changes and unresolved conflicts (merge.differences.status counters). */
  get stats(): { changes: number; conflicts: number } {
    const states = this.states;
    let changes = 0;
    let conflicts = 0;
    for (const c of this.changes) {
      if (isResolved(states[c.index])) continue;
      if (c.kind === 'conflict') conflicts++;
      else changes++;
    }
    return { changes, conflicts };
  }

  get contentModified() {
    return modelValue(this.views.result.state).contentModified;
  }

  resultLines(): string[] {
    return this.views.result.state.doc.toString().split('\n');
  }

  // ---------------------------------------------------------------- presentation gating (Rust stays authoritative)

  /** DiffUtil.getLinesContent over the result editor document, without splitting it. */
  private resultRangeText(start: number, end: number): string {
    const doc = this.views.result.state.doc;
    if (end <= start || start < 0 || start >= doc.lines) return '';
    return doc.sliceString(doc.line(start + 1).from, doc.line(Math.min(end, doc.lines)).to);
  }

  /** The result text of the change differs from the base (it was edited). */
  private isChangeRangeModified(i: number): boolean {
    const c = this.changes[i];
    const s = this.states[i];
    return (
      linesContent(this.sides.base, c.base) !== this.resultRangeText(s.start, s.end) ||
      c.base[1] - c.base[0] !== s.end - s.start
    );
  }

  /**
   * MergeConflictModel.canResolveChangeAutomatically, as button / gutter gating only: the WASM
   * `resolveChangeAuto` command re-validates independently before doing anything.
   */
  canResolveAutomatically(i: number, side: ThreeSide): boolean {
    const c = this.changes[i];
    const s = this.states[i];
    if (c.kind === 'conflict')
      return side === 'base' && c.canResolve && !s.resolvedLeft && !s.resolvedRight && !this.isChangeRangeModified(i);
    const isChangeSide = side === 'base' ? true : isChange(c, side);
    return !isResolved(s) && isChangeSide && !this.isChangeRangeModified(i);
  }

  // ---------------------------------------------------------------- merge commands (all one WASM runMergeCommand)

  private command(cmd: wasm.MergeCommand | wasm.MergeCommand[]) {
    if (!this.resultLocked) runCommand(this.views.result, this.changes, this.sides, cmd);
  }

  /** Gutter "Accept" (replaceSingleChange); `resolve` = Ctrl+click. */
  apply(i: number, side: Side, resolve = false) {
    this.command({ kind: 'replaceChange', index: i, side, append: resolve });
  }

  /** Gutter "Ignore" */
  ignore(i: number, side: Side, resolve = false) {
    this.command({ kind: 'ignoreChange', index: i, side, resolve });
  }

  /** Gutter "Resolve" (magic wand) */
  resolve(i: number) {
    this.command({ kind: 'resolveChangeAuto', index: i });
  }

  hasNonConflicting(side: ThreeSide) {
    return this.changes.some((c) => c.kind !== 'conflict' && this.canResolveAutomatically(c.index, side));
  }

  /** Apply Non-Conflicting Changes (Left / All / Right). */
  applyNonConflicting(side: ThreeSide, scroll = true) {
    this.command({ kind: 'applyNonConflicted', side });
    if (scroll) this.goTo(this.firstUnresolved(), true);
  }

  hasResolvable() {
    return this.changes.some((c) => this.canResolveAutomatically(c.index, 'base'));
  }

  /** Resolve Simple Conflicts (applyResolvableConflictedChanges) */
  resolveSimpleConflicts() {
    this.command({ kind: 'resolveAllAuto' });
    this.goTo(this.firstUnresolved(), true);
  }

  /** Revert Conflict Resolution */
  revertAll() {
    this.command({ kind: 'resetAll' });
  }

  acceptSide(side: Side) {
    this.command({ kind: 'acceptSide', side });
  }

  markAllResolved() {
    this.command({ kind: 'markAllResolved' });
  }

  undo() {
    if (!this.resultLocked) undo(this.views.result);
  }

  redo() {
    if (!this.resultLocked) redo(this.views.result);
  }

  /** Recomputes the changes with new settings (ignore policy) and starts the merge over. */
  restart(settings: MergeSettings) {
    this.langGen++;
    this.cancelFrames();
    this.settings = settings;
    for (const v of Object.values(this.views)) v.destroy();
    this.expandedGroups.clear();
    // undefined would default to the original, now discarded checkpoint.
    this.mount(this.hosts, this.dividers, null);
  }

  // ---------------------------------------------------------------- selected changes (ApplySelectedChangesActionBase)

  private selectedLines(pane: Pane): Set<number> {
    const v = this.views[pane];
    const out = new Set<number>();
    for (const r of v.state.selection.ranges) {
      const l0 = v.state.doc.lineAt(r.from).number - 1;
      let l1 = v.state.doc.lineAt(r.to).number - 1;
      if (!r.empty && l1 > l0 && v.state.doc.line(l1 + 1).from === r.to) l1--;
      for (let l = l0; l <= l1; l++) out.add(l);
    }
    return out;
  }

  private range(i: number, pane: Pane): [number, number] {
    if (pane === 'result') {
      const s = this.states[i];
      return [s.start, s.end];
    }
    return this.changes[i][pane];
  }

  /** DiffUtil.isSelectedByLine */
  private selectedChanges(pane: Pane, enabled: (c: MergeChange, s: ChangeState) => boolean): number[] {
    const lines = this.selectedLines(pane);
    const states = this.states;
    return this.changes
      .filter((c) => enabled(c, states[c.index]))
      .filter((c) => {
        const [l1, l2] = this.range(c.index, pane);
        if (l1 === l2) return lines.has(l1);
        for (let l = l1; l < l2; l++) if (lines.has(l)) return true;
        return false;
      })
      .map((c) => c.index);
  }

  /** Accept (Diff.ApplyLeftSide / Diff.ApplyRightSide) and "Resolve using Left / Right" on the selected changes. */
  applySelected(pane: Pane, side: Side, resolve: boolean) {
    const ids = this.selectedChanges(pane, (_c, s) => !isSideResolved(s, side));
    if (ids.length)
      this.command(ids.map((i) => ({ kind: 'replaceChange', index: i, side, append: resolve }) as wasm.MergeCommand));
  }

  ignoreSelectedSide(pane: Pane, side: Side) {
    const ids = this.selectedChanges(pane, (_c, s) => !isSideResolved(s, side));
    if (ids.length)
      this.command(ids.map((i) => ({ kind: 'ignoreChange', index: i, side, resolve: false }) as wasm.MergeCommand));
  }

  ignoreSelected() {
    const ids = this.selectedChanges('result', (_c, s) => !isResolved(s));
    if (ids.length) this.command(ids.map((i) => ({ kind: 'markResolved', index: i }) as wasm.MergeCommand));
  }

  resolveSelected() {
    const ids = this.selectedChanges('result', (c) => this.canResolveAutomatically(c.index, 'base'));
    if (ids.length) this.command(ids.map((i) => ({ kind: 'resolveChangeAuto', index: i }) as wasm.MergeCommand));
  }

  /** The editor context menu (MergeThreesideViewer.createEditorPopupActions); hidden actions are left out like IntelliJ. */
  contextMenu(
    pane: Pane,
    toggles: {
      clipboard: { cut: MenuEntry; copy: MenuEntry; paste: MenuEntry };
      toggleCollapse: () => void;
      toggleSync: () => void;
    },
  ): MenuEntry[] {
    const has = (enabled: (c: MergeChange, s: ChangeState) => boolean) =>
      this.selectedChanges(pane, enabled).length > 0;
    const sideOpen = (side: Side) => (_c: MergeChange, s: ChangeState) => !isSideResolved(s, side);
    const items: MenuEntry[] = [];
    if (pane === 'left' || pane === 'result') {
      if (has(sideOpen('left')))
        items.push({
          label: pane === 'result' ? t('Accept Left Side') : t('Accept'),
          icon: 'diff/arrowRight@14x14',
          shortcut: 'Ctrl+Alt+R',
          action: () => this.applySelected(pane, 'left', false),
        });
    }
    if (pane === 'right' || pane === 'result') {
      if (has(sideOpen('right')))
        items.push({
          label: pane === 'result' ? t('Accept Right Side') : t('Accept'),
          icon: 'diff/arrow@14x14',
          shortcut: 'Ctrl+Alt+A',
          action: () => this.applySelected(pane, 'right', false),
        });
    }
    if ((pane === 'left' || pane === 'result') && has(sideOpen('left')))
      items.push({ label: t('Resolve using Left'), action: () => this.applySelected(pane, 'left', true) });
    if ((pane === 'right' || pane === 'result') && has(sideOpen('right')))
      items.push({ label: t('Resolve using Right'), action: () => this.applySelected(pane, 'right', true) });
    if (pane === 'left' && has(sideOpen('left')))
      items.push({
        label: t('Ignore'),
        icon: 'diff/remove@14x14',
        action: () => this.ignoreSelectedSide(pane, 'left'),
      });
    if (pane === 'right' && has(sideOpen('right')))
      items.push({
        label: t('Ignore'),
        icon: 'diff/remove@14x14',
        action: () => this.ignoreSelectedSide(pane, 'right'),
      });
    if (pane === 'result') {
      if (has((c) => this.canResolveAutomatically(c.index, 'base')))
        items.push({
          label: t('Resolve Automatically'),
          icon: 'diff/magicResolve@14x14',
          action: () => this.resolveSelected(),
        });
      if (has((_c, s) => !isResolved(s)))
        items.push({ label: t('Ignore'), icon: 'diff/remove@14x14', action: () => this.ignoreSelected() });
    }
    items.push({ separator: true });
    if (pane === 'result') items.push(toggles.clipboard.cut, toggles.clipboard.copy, toggles.clipboard.paste);
    else items.push(toggles.clipboard.copy);
    items.push({ separator: true });
    if (this.init.contextLines !== -1)
      items.push({
        label: t('Collapse Unchanged Fragments'),
        checked: this.settings.collapseUnchanged,
        action: toggles.toggleCollapse,
      });
    items.push({ label: t('Synchronize Scrolling'), checked: this.settings.syncScroll, action: toggles.toggleSync });
    return items;
  }

  // ---------------------------------------------------------------- clipboard (Cut / Copy / Paste)

  /** Newest request wins, even if it fails or the user returns to the same selection. */
  beginClipboardRequest() {
    const epoch = ++this.clipboardEpoch;
    const view = this.views.result;
    return () => epoch === this.clipboardEpoch && this.views.result === view && view.dom.isConnected;
  }

  /**
   * Cut / Copy / Paste. Without a selection, Copy and Cut take the caret lines like IntelliJ and
   * CodeMirror; the host clipboard write itself is done by the caller (main.tsx).
   */
  private clipboardRanges(pane: Pane): { from: number; to: number }[] {
    const s = this.views[pane].state;
    const selected = s.selection.ranges.filter((r) => !r.empty);
    if (selected.length) return selected.map((r) => ({ from: r.from, to: r.to }));
    const lines: { from: number; to: number }[] = [];
    for (const r of s.selection.ranges) {
      const line = s.doc.lineAt(r.head);
      if (lines.some((l) => l.from === line.from)) continue;
      lines.push({ from: line.from, to: Math.min(line.to + 1, s.doc.length) });
    }
    return lines;
  }

  copyText(pane: Pane): string {
    const s = this.views[pane].state;
    const ranges = this.clipboardRanges(pane);
    const linewise = s.selection.ranges.every((r) => r.empty);
    return ranges.map((r) => s.sliceDoc(r.from, r.to)).join(linewise ? '' : s.lineBreak);
  }

  /** Only after the clipboard write succeeded and the original selection is still active. */
  deleteCutSelection() {
    if (this.resultLocked) return;
    this.views.result.dispatch({
      changes: this.clipboardRanges('result'),
      userEvent: 'delete.cut',
      scrollIntoView: true,
    });
  }

  paste(text: string) {
    if (this.resultLocked) return;
    const v = this.views.result;
    v.dispatch(v.state.replaceSelection(text), { userEvent: 'input.paste', scrollIntoView: true });
    v.focus();
  }

  selectionText(pane: Pane): string {
    const v = this.views[pane];
    const r = v.state.selection.main;
    if (!r.empty) return v.state.sliceDoc(r.from, r.to);
    return v.state.doc.toString();
  }

  // ---------------------------------------------------------------- navigation

  firstUnresolved(): number {
    const states = this.states;
    return this.changes.findIndex((c) => !isResolved(states[c.index]));
  }

  canNavigate(dir: 1 | -1): boolean {
    const states = this.states;
    const line = this.views.result.state.doc.lineAt(this.views.result.state.selection.main.head).number - 1;
    const open = this.changes.filter((c) => !isResolved(states[c.index]));
    return dir > 0
      ? open.some((c) => states[c.index].start > line) || open.length > 0
      : open.some((c) => states[c.index].start < line) || open.length > 0;
  }

  /** Previous / Next Difference (F7 / Shift+F7). */
  navigate(dir: 1 | -1) {
    const states = this.states;
    const line = this.views.result.state.doc.lineAt(this.views.result.state.selection.main.head).number - 1;
    const open = this.changes.filter((c) => !isResolved(states[c.index])).map((c) => c.index);
    if (!open.length) return;
    let target: number;
    if (dir > 0) target = open.find((i) => states[i].start > line) ?? open[0];
    else
      target =
        [...open].reverse().find((i) => states[i].end <= line && states[i].start < line) ?? open[open.length - 1];
    this.goTo(target, true);
  }

  goTo(i: number, focus: boolean) {
    if (i < 0 || !this.views) return;
    const st = this.states[i];
    const v = this.views.result;
    // Expand a folded fragment that hides the change.
    const pos = v.state.doc.line(Math.min(v.state.doc.lines, st.start + 1)).from;
    v.dispatch({ selection: { anchor: pos }, effects: EditorView.scrollIntoView(pos, { y: 'center' }) });
    if (focus) v.focus();
    if (this.goToFrame) cancelAnimationFrame(this.goToFrame);
    this.goToFrame = requestAnimationFrame(() => {
      this.goToFrame = 0;
      if (!this.destroyed) this.syncFrom('result');
    });
  }

  private mergeKeymap(pane: Pane) {
    return [
      // Apply Changes runs on document keydown. Block CodeMirror's insertBlankLine
      // first, without stopping the event from reaching the merge window.
      { key: 'Mod-Enter', run: () => true },
      // F7 / Shift+F7 bubble to the window's document handler; never navigate twice.
      { key: 'Mod-Alt-ArrowDown', run: () => (this.navigate(1), true) },
      { key: 'Mod-Alt-ArrowUp', run: () => (this.navigate(-1), true) },
      // The physical-Control forms keep working where they already did (they were the only match before Mod-).
      { key: 'Ctrl-Alt-ArrowDown', run: () => (this.navigate(1), true) },
      { key: 'Ctrl-Alt-ArrowUp', run: () => (this.navigate(-1), true) },
      // Diff.ApplyLeftSide / Diff.ApplyRightSide: consumed even when there is nothing to do.
      { key: 'Mod-Alt-r', run: () => (pane !== 'right' && this.applySelected(pane, 'left', false), true) },
      { key: 'Mod-Alt-a', run: () => (pane !== 'left' && this.applySelected(pane, 'right', false), true) },
      { key: 'Ctrl-Alt-r', run: () => (pane !== 'right' && this.applySelected(pane, 'left', false), true) },
      { key: 'Ctrl-Alt-a', run: () => (pane !== 'left' && this.applySelected(pane, 'right', false), true) },
    ];
  }

  // ---------------------------------------------------------------- highlighting, operations, folding

  /** Recomputes decorations, gutter operations and folding from the current model. */
  refresh() {
    if (!this.views) return;
    const states = this.states;
    const regions: Record<Pane, Region[]> = { left: [], result: [], right: [] };
    const ops: Record<Pane, { line: number; ops: Operation[] }[]> = { left: [], result: [], right: [] };
    const words = this.settings.highlight === 'words';
    const policy = this.settings.ignore === 'whitespace' ? 'ignoreWhitespaces' : 'default';
    for (const c of this.changes) {
      const st = states[c.index];
      const resolved = isResolved(st);
      let inner: InnerDifferences | undefined;
      if (words && !resolved && (c.kind === 'modified' || c.kind === 'conflict')) {
        const lt = linesContent(this.sides.left, c.left);
        const bt = this.resultRangeText(st.start, st.end);
        const rt = linesContent(this.sides.right, c.right);
        if (lt.length + bt.length + rt.length < 20000) inner = wasm.computeInnerDifferences(bt, lt, rt, policy);
      }
      regions.result.push({ l0: st.start, l1: st.end, kind: c.kind, resolved, inner: inner?.base });
      for (const side of ['left', 'right'] as Side[]) {
        if (!isChange(c, side)) continue;
        const sideResolved = isSideResolved(st, side);
        regions[side].push({
          l0: c[side][0],
          l1: c[side][1],
          kind: c.kind,
          resolved: sideResolved,
          inner: inner?.[side],
        });
        if (!sideResolved) {
          const tip = (text: string) =>
            c.kind === 'conflict' ? formatHint(t('{0}\nCtrl+click to resolve conflict', text)) : text;
          const apply: Operation = {
            i: c.index,
            action: 'apply',
            side,
            icon:
              side === 'left'
                ? st.oneside
                  ? ICONS.appendLeft
                  : ICONS.applyLeft
                : st.oneside
                  ? ICONS.appendRight
                  : ICONS.applyRight,
            tooltip: tip(t('Accept')),
          };
          const ignore: Operation = {
            i: c.index,
            action: 'ignore',
            side,
            icon: ICONS.ignore,
            tooltip: tip(t('Ignore')),
          };
          ops[side].push({ line: c[side][0], ops: [apply, ignore] });
        }
      }
      if (c.kind === 'conflict' && this.canResolveAutomatically(c.index, 'base')) {
        ops.result.push({
          line: st.start,
          ops: [{ i: c.index, action: 'resolve', side: 'result', icon: ICONS.resolve, tooltip: t('Resolve') }],
        });
      }
    }
    const h = this.settings.highlight;
    const url = this.dark ? this.iconUrlDark : this.iconUrlLight;
    const folds = this.computeFolds();
    for (const p of ['left', 'result', 'right'] as Pane[]) {
      const v = this.views[p];
      const doc = v.state.doc;
      v.dispatch({
        effects: [
          setDecorations.of(buildDecorations(doc, regions[p], h)),
          setGutterClasses.of(gutterClasses(doc, regions[p])),
          setOperations.of(buildOperations(doc, ops[p], url)),
          setFolds.of(buildFolds(doc, folds[p])),
        ],
      });
    }
    this.schedule();
  }

  setHighlight(h: MergeSettings['highlight']) {
    this.settings = { ...this.settings, highlight: h };
    this.refresh();
  }

  setCollapse(collapse: boolean) {
    this.settings = { ...this.settings, collapseUnchanged: collapse };
    this.expandedGroups.clear();
    this.refresh();
    this.scheduleResetLeftScroll();
  }

  expandFold(group: number) {
    this.expandedGroups.add(group);
    this.refresh();
    this.scheduleResetLeftScroll();
  }

  /** FoldingModelSupport: unchanged fragments longer than twice the context are collapsed in all three editors. */
  private computeFolds(): Record<Pane, Fold[]> {
    const out: Record<Pane, Fold[]> = { left: [], result: [], right: [] };
    const ctx = this.init.contextLines;
    if (!this.settings.collapseUnchanged || ctx < 0) return out;
    const states = this.states;
    const ranges: Record<Pane, [number, number][]> = {
      left: this.changes.map((c) => c.left),
      right: this.changes.map((c) => c.right),
      result: this.changes.map((c) => [states[c.index].start, states[c.index].end] as [number, number]),
    };
    for (const p of ['left', 'result', 'right'] as Pane[]) {
      const lineCount = this.views[p].state.doc.lines;
      const r = ranges[p];
      for (let g = 0; g <= r.length; g++) {
        if (this.expandedGroups.has(g)) continue;
        const gapStart = g === 0 ? 0 : r[g - 1][1];
        const gapEnd = g === r.length ? lineCount : r[g][0];
        const s = g === 0 ? 0 : gapStart + ctx;
        const e = g === r.length ? lineCount : gapEnd - ctx;
        if (e - s >= 2) out[p].push({ l0: s, l1: e, group: g });
      }
    }
    return out;
  }

  // ---------------------------------------------------------------- scrolling (SyncScrollSupport)

  private onScroll(p: Pane) {
    if (this.syncIgnore.has(p)) {
      this.syncIgnore.delete(p);
    } else if (this.settings.syncScroll) {
      this.syncFrom(p);
    }
    this.schedule();
  }

  /** Line correspondences between a side and the result: [sideLine, resultLine] anchors in order. */
  private anchors(side: Side): [number, number][] {
    const out: [number, number][] = [[0, 0]];
    const states = this.states;
    for (const c of this.changes) {
      out.push([c[side][0], states[c.index].start], [c[side][1], states[c.index].end]);
    }
    out.push([this.views[side].state.doc.lines, this.views.result.state.doc.lines]);
    return out;
  }

  private mapLine(line: number, from: Pane, to: Pane): number {
    if (from === to) return line;
    if (from !== 'result' && to !== 'result') return this.mapLine(this.mapLine(line, from, 'result'), 'result', to);
    const side = (from === 'result' ? to : from) as Side;
    const pairs = this.anchors(side).map(([s, r]) => (from === 'result' ? [r, s] : [s, r]));
    for (let k = 1; k < pairs.length; k++) {
      const [a0, b0] = pairs[k - 1];
      const [a1, b1] = pairs[k];
      if (line <= a1) {
        if (a1 === a0) return b1;
        return b0 + ((line - a0) * (b1 - b0)) / (a1 - a0);
      }
    }
    const last = pairs[pairs.length - 1];
    return last[1] + (line - last[0]);
  }

  /** Keeps the middle line of every pane on the same change. */
  syncFrom(master: Pane) {
    if (!this.views) return;
    const m = this.views[master];
    const mScroller = m.scrollDOM;
    const mMax = Math.max(0, mScroller.scrollHeight - mScroller.clientHeight);
    const atTop = mScroller.scrollTop <= 0;
    const atBottom = mMax > 0 && mScroller.scrollTop >= mMax - 1;
    const mid = mScroller.scrollTop + mScroller.clientHeight / 2;
    const block = m.lineBlockAtHeight(mid);
    const startLine = m.state.doc.lineAt(block.from).number - 1;
    const endLine = m.state.doc.lineAt(block.to).number;
    const span = Math.max(1, endLine - startLine);
    const line = startLine + ((mid - block.top) / Math.max(1, block.height)) * span;
    for (const p of ['left', 'result', 'right'] as Pane[]) {
      if (p === master) continue;
      const v = this.views[p];
      const scroller = v.scrollDOM;
      const maxTop = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
      let nextTop: number;
      if (atTop) {
        nextTop = 0;
      } else if (atBottom) {
        nextTop = maxTop;
      } else {
        const target = this.mapLine(line, master, p);
        const n = Math.max(0, Math.min(v.state.doc.lines - 1, Math.floor(target)));
        const b = v.lineBlockAt(v.state.doc.line(n + 1).from);
        const bStart = v.state.doc.lineAt(b.from).number - 1;
        const bEnd = v.state.doc.lineAt(b.to).number;
        const bSpan = Math.max(1, bEnd - bStart);
        const frac = Math.max(0, Math.min(1, (target - bStart) / bSpan));
        const y = b.top + frac * b.height;
        nextTop = Math.max(0, Math.min(maxTop, y - scroller.clientHeight / 2));
      }
      if (Math.abs(scroller.scrollTop - nextTop) >= 0.5) {
        this.syncIgnore.add(p);
        scroller.scrollTop = nextTop;
      }
    }
    if (this.syncFrame) cancelAnimationFrame(this.syncFrame);
    this.syncFrame = requestAnimationFrame(() => {
      this.syncFrame = 0;
      this.syncIgnore.clear();
    });
  }

  // ---------------------------------------------------------------- dividers (DiffDividerDrawUtil)

  schedule() {
    if (this.frame || this.destroyed) return;
    this.frame = requestAnimationFrame(() => {
      this.frame = 0;
      if (!this.destroyed) this.paint();
    });
  }

  /** y of the top of 0-based line `n` in pane coordinates (n may be the line count: bottom of the text). */
  private lineY(p: Pane, n: number, offset: number): number {
    const v = this.views[p];
    const doc = v.state.doc;
    if (n >= doc.lines) return v.lineBlockAt(doc.line(doc.lines).from).bottom + offset;
    return v.lineBlockAt(doc.line(n + 1).from).top + offset;
  }

  private paint() {
    if (!this.views) return;
    const states = this.states;
    const offsets: Record<Pane, number> = {
      left: this.views.left.documentTop - this.hosts.left.getBoundingClientRect().top,
      result: this.views.result.documentTop - this.hosts.result.getBoundingClientRect().top,
      right: this.views.right.documentTop - this.hosts.right.getBoundingClientRect().top,
    };
    const specs: Record<Side, { cls: string; d: string }[]> = { left: [], right: [] };
    const h = this.hosts.result.clientHeight;
    const visible = (y0: number, y1: number) => y1 >= -20 && y0 <= h + 20;
    for (const c of this.changes) {
      const st = states[c.index];
      const ry0 = this.lineY('result', st.start, offsets.result);
      const ry1 = st.end === st.start ? ry0 : this.lineY('result', st.end, offsets.result);
      for (const side of ['left', 'right'] as Side[]) {
        if (!isChange(c, side)) continue;
        const sy0 = this.lineY(side, c[side][0], offsets[side]);
        const sy1 = c[side][1] === c[side][0] ? sy0 : this.lineY(side, c[side][1], offsets[side]);
        if (!visible(Math.min(sy0, ry0), Math.max(sy1, ry1))) continue;
        specs[side].push(...connectorSpecs(side, sy0, sy1, ry0, ry1, c.kind, isSideResolved(st, side)));
      }
    }
    this.syncDividerPaths('left', this.dividers[0], specs.left);
    this.syncDividerPaths('right', this.dividers[1], specs.right);
  }

  private syncDividerPaths(side: Side, svg: SVGSVGElement, items: { cls: string; d: string }[]) {
    const pool = this.pathPool[side];
    for (let k = 0; k < items.length; k++) {
      let el = pool[k];
      if (!el) {
        el = document.createElementNS('http://www.w3.org/2000/svg', 'path');
        pool.push(el);
        svg.appendChild(el);
      }
      if (el.getAttribute('class') !== items[k].cls) el.setAttribute('class', items[k].cls);
      if (el.getAttribute('d') !== items[k].d) el.setAttribute('d', items[k].d);
    }
    while (pool.length > items.length) {
      pool.pop()!.remove();
    }
  }
}

class SpacerMarker extends GutterMarker {
  constructor(readonly count: number) {
    super();
  }
  override toDOM() {
    const el = document.createElement('div');
    el.className = 'mg-ops';
    el.style.width = `${this.count * 16}px`;
    return el;
  }
}

function buildOperations(doc: Text, items: { line: number; ops: Operation[] }[], url: (icon: string) => string) {
  const b = new RangeSetBuilder<GutterMarker>();
  const byLine = new Map<number, Operation[]>();
  for (const it of items) {
    const line = Math.min(it.line, doc.lines - 1);
    byLine.set(line, [...(byLine.get(line) ?? []), ...it.ops]);
  }
  for (const [line, ops] of [...byLine].sort((a, z) => a[0] - z[0])) {
    const pos = doc.line(line + 1).from;
    b.add(pos, pos, new OperationsMarker(ops, url));
  }
  return b.finish();
}

const W = 30;

/**
 * IntelliJ's curved divider polygon between a side range and the result range: filled while unresolved
 * (with 1px border strokes), a dotted outline once resolved (DiffDividerDrawUtil.ResolvablePainter).
 */
function connectorSpecs(
  side: Side,
  sy0: number,
  sy1: number,
  ry0: number,
  ry1: number,
  kind: string,
  resolved: boolean,
): { cls: string; d: string }[] {
  // Left divider: side on x=0, result on x=W. Right divider: result on x=0, side on x=W.
  const [x0, y00, y01, x1, y10, y11] = side === 'left' ? [0, sy0, sy1, W, ry0, ry1] : [0, ry0, ry1, W, sy0, sy1];
  const mx = (x0 + x1) / 2;
  const clampTop = (y: number) => (Math.abs(y) < 0.5 ? 0.5 : y);
  const topStroke = `M${x0},${clampTop(y00)} C${mx},${clampTop(y00)} ${mx},${clampTop(y10)} ${x1},${clampTop(y10)}`;
  const top = `M${x0},${y00} C${mx},${y00} ${mx},${y10} ${x1},${y10}`;
  const empty = y00 === y01 && y10 === y11;
  const cls = `mg-${kind}${resolved ? ' mg-resolved' : ''}`;
  if (empty) return [{ cls: `mg-conn-line ${cls}`, d: topStroke }];
  const bottom = `M${x1},${y11} C${mx},${y11} ${mx},${y01} ${x0},${y01}`;
  if (resolved) {
    return [
      { cls: `mg-conn-line ${cls}`, d: topStroke },
      { cls: `mg-conn-line ${cls}`, d: bottom },
    ];
  }
  const d = `${top} L${x1},${y11} C${mx},${y11} ${mx},${y01} ${x0},${y01} Z`;
  return [
    { cls: `mg-conn ${cls}`, d },
    { cls: `mg-conn-border mg-${kind}`, d: topStroke },
    { cls: `mg-conn-border mg-${kind}`, d: bottom },
  ];
}

// ---------------------------------------------------------------- status texts (DiffBundle, vendor shared/mergeModel)

/** merge.differences.status.text: "2 changes, 1 conflict" / "No changes, No conflicts". */
export function statusText(s: { changes: number; conflicts: number }): string {
  const ch = s.changes === 0 ? t('No changes') : s.changes === 1 ? t('1 change') : t('{0} changes', s.changes);
  const co =
    s.conflicts === 0 ? t('No conflicts') : s.conflicts === 1 ? t('1 conflict') : t('{0} conflicts', s.conflicts);
  return t('{0}, {1}', ch, co);
}

/** merge.dialog.apply.partially.resolved.changes.confirmation.message */
export function unprocessedMessage(s: { changes: number; conflicts: number }): string {
  const { changes, conflicts } = s;
  const ch = changes === 0 ? '' : changes === 1 ? t('one change') : t('{0} changes', changes);
  const co = conflicts === 0 ? '' : conflicts === 1 ? t('one conflict') : t('{0} conflicts', conflicts);
  const what = ch && co ? t('{0} and {1}', ch, co) : ch || co;
  return changes + conflicts === 1
    ? t('There is {0} left unprocessed.\nSave changes and mark the conflict resolved anyway?', what)
    : t('There are {0} left unprocessed.\nSave changes and mark the conflict resolved anyway?', what);
}

/** iterative.merge.dialog.apply.partially.resolved.changes.confirmation.message */
export function iterativeUnprocessedMessage(conflicts: number, changes: number): string {
  const co =
    conflicts === 0 ? '' : conflicts === 1 ? t('1 unresolved conflict') : t('{0} unresolved conflicts', conflicts);
  const ch = changes === 0 ? '' : changes === 1 ? t('1 unprocessed change') : t('{0} unprocessed changes', changes);
  const what = co && ch ? t('{0} and {1}', co, ch) : co || ch;
  return conflicts + changes === 1
    ? t('{0} still remains. The file will be saved exactly as shown in the Result pane.', what)
    : t('{0} still remain. The file will be saved exactly as shown in the Result pane.', what);
}
