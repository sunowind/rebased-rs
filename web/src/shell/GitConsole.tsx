// Git Console tool window (Wave 1 P0-D): the live feed of git commands Rebased runs, with per-kind
// colors, timestamps, a clear action (`app.clearConsole`), auto scroll-to-bottom and a kind filter
// popup. The lines arrive as `app` / `console` events (docs/CONTRACTS.md §3).

import { useEffect, useRef, useState } from 'preact/hooks';
import { ActionButton } from '../lib/components';
import { Icon } from '../lib/icons';
import { t } from '../lib/l10n';
import type { ConsoleLineEvent, ConsoleLineKind } from '../types/bindings';
import './gitConsoleReadability.css';

const ALL_KINDS: readonly ConsoleLineKind[] = ['cmd', 'out', 'err', 'done'];

function kindLabel(kind: ConsoleLineKind): string {
  switch (kind) {
    case 'cmd':
      return t('Commands');
    case 'out':
      return t('Output');
    case 'err':
      return t('Errors');
    case 'done':
      return t('Exit status');
  }
}

/** Time column of the console: locale-aware, 24h, tabular digits (the CSS keeps the column aligned). */
const TIME_FORMAT = new Intl.DateTimeFormat(undefined, {
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hour12: false,
});

function fmtTime(ts: number): string {
  return TIME_FORMAT.format(new Date(ts));
}

export function GitConsole({
  lines,
  onClear,
  onCollapse,
}: {
  lines: ConsoleLineEvent[];
  onClear: () => void;
  onCollapse: () => void;
}) {
  const [kinds, setKinds] = useState<ReadonlySet<ConsoleLineKind>>(() => new Set(ALL_KINDS));
  const bodyRef = useRef<HTMLDivElement>(null);
  const stick = useRef(true);

  // Auto scroll to the bottom while the user has not scrolled up.
  useEffect(() => {
    const el = bodyRef.current;
    if (el && stick.current) el.scrollTop = el.scrollHeight;
  }, [lines]);

  const onScroll = () => {
    const el = bodyRef.current!;
    stick.current = el.scrollTop + el.clientHeight >= el.scrollHeight - 24;
  };

  const visible = lines.filter((l) => kinds.has(l.kind));

  return (
    <div class="git-console">
      <div class="console-header">
        <Icon name="general/listFiles" size={14} />
        <span class="title">{t('Git Console')}</span>
        <span class="spacer" />
        <ActionButton
          icon="general/filter"
          tip={t('Show line kinds')}
          toggled={kinds.size < ALL_KINDS.length}
          menu={() =>
            ALL_KINDS.map((kind) => ({
              label: kindLabel(kind),
              checked: kinds.has(kind),
              action: () =>
                setKinds((prev) => {
                  const next = new Set(prev);
                  if (next.has(kind)) next.delete(kind);
                  else next.add(kind);
                  // Never leave the console with everything filtered out.
                  return next.size ? next : new Set([kind]);
                }),
            }))
          }
        />
        <ActionButton icon="general/delete" tip={t('Clear')} onClick={onClear} />
        <ActionButton icon="general/hide" tip={t('Hide')} onClick={onCollapse} />
      </div>
      <div class="console-body" ref={bodyRef} onScroll={onScroll}>
        {visible.length === 0 ? (
          <div class="empty-text" role="status">
            {lines.length ? t('No lines match the selected kinds.') : t('The Git Console is empty.')}
          </div>
        ) : (
          visible.map((l, i) => (
            <div class={`console-line k-${l.kind}`} key={i}>
              <span class="console-time">{fmtTime(l.ts)}</span>
              <span class="console-text">
                {l.kind === 'cmd' ? '$ ' : ''}
                {l.text}
              </span>
              {l.kind === 'done' && l.exitCode != null && (
                <span class={`console-exit${l.exitCode !== 0 ? ' console-exit-failed' : ''}`}>
                  {t('Exit code {0}', l.exitCode)}
                </span>
              )}
            </div>
          ))
        )}
      </div>
    </div>
  );
}
