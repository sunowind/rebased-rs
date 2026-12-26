// Commit graph lane rendering (IntelliJ VcsLogGraphTable). Rows and edges are laid out on the
// host (RowData.g / GraphRow); this file only draws them: lane colors follow the IntelliJ
// DefaultColorGenerator, long edges get dashed stubs with jump arrows, HEAD commits get the
// double circle.

import type { GraphEdge, GraphRow } from '../types/bindings';
import { t } from '../lib/l10n';
import { theme } from '../lib/theme';

const LANE = 14;
export const ROW_H = 26;
const R = 3.6;
const ARROW = 3.5;

let cache = new Map<number, string>();
let sat = 0.6;
let bri = 0.6;
let ready = false;

/**
 * Re-reads the graph saturation / brightness from the theme (base.css --graph-saturation /
 * --graph-brightness). Call after a theme change.
 */
export function updateGraphTheme() {
  const style = getComputedStyle(document.body);
  sat = parseFloat(style.getPropertyValue('--graph-saturation')) || 0.6;
  bri = parseFloat(style.getPropertyValue('--graph-brightness')) || (theme.dark ? 0.6 : 0.7);
  cache = new Map();
  ready = true;
}

/** Graph color for a color id (IntelliJ DefaultColorGenerator: pseudo-random hue per lane). */
function graphColor(colorId: number, saturation: number, brightness: number): string {
  const rangeFix = (n: number) => Math.abs(n % 100) + 70;
  const r = rangeFix(colorId * 200 + 30);
  const g = rangeFix(colorId * 130 + 50);
  const b = rangeFix(colorId * 90 + 100);
  const hue = rgbToHue(r, g, b);
  const [rr, gg, bb] = hsbToRgb(hue, saturation, brightness);
  return `rgb(${rr},${gg},${bb})`;
}

function rgbToHue(r: number, g: number, b: number): number {
  const max = Math.max(r, g, b);
  const min = Math.min(r, g, b);
  if (max === min) return 0;
  const d = max - min;
  const rc = (max - r) / d;
  const gc = (max - g) / d;
  const bc = (max - b) / d;
  let h: number;
  if (r === max) h = bc - gc;
  else if (g === max) h = 2 + rc - bc;
  else h = 4 + gc - rc;
  h /= 6;
  if (h < 0) h += 1;
  return h;
}

/** java.awt.Color.HSBtoRGB */
function hsbToRgb(hue: number, saturation: number, brightness: number): [number, number, number] {
  if (saturation === 0) {
    const v = Math.floor(brightness * 255 + 0.5);
    return [v, v, v];
  }
  const h = (hue - Math.floor(hue)) * 6;
  const f = h - Math.floor(h);
  const p = brightness * (1 - saturation);
  const q = brightness * (1 - saturation * f);
  const tt = brightness * (1 - saturation * (1 - f));
  let r = 0;
  let g = 0;
  let b = 0;
  switch (Math.floor(h)) {
    case 0:
      [r, g, b] = [brightness, tt, p];
      break;
    case 1:
      [r, g, b] = [q, brightness, p];
      break;
    case 2:
      [r, g, b] = [p, brightness, tt];
      break;
    case 3:
      [r, g, b] = [p, q, brightness];
      break;
    case 4:
      [r, g, b] = [tt, p, brightness];
      break;
    case 5:
      [r, g, b] = [brightness, p, q];
      break;
  }
  return [Math.floor(r * 255 + 0.5), Math.floor(g * 255 + 0.5), Math.floor(b * 255 + 0.5)];
}

function laneColor(id: number): string {
  // The first render happens before the mount effect: read the theme variables synchronously so a Light
  // theme does not paint its lanes with the dark default colors first.
  if (!ready) updateGraphTheme();
  let c = cache.get(id);
  if (!c) cache.set(id, (c = graphColor(id, sat, bri)));
  return c;
}

const x = (lane: number) => lane * LANE + LANE / 2 + 2;
const y = (v: number) => (v * ROW_H) / 2;

/** Arrow head of a long edge stub (EdgePrintElement.Type.DOWN / UP). */
function arrowPath(e: GraphEdge): string {
  const through = e.fromY === 0 && e.toY === 2;
  // Stubs end (down) or start (up) at the middle of the row; full edges get the arrow at their middle.
  const ax = through ? (x(e.fromLane) + x(e.toLane)) / 2 : e.arrow === 'down' ? x(e.toLane) : x(e.fromLane);
  const tip = through
    ? ROW_H / 2 + (e.arrow === 'down' ? ARROW / 2 : -ARROW / 2)
    : e.arrow === 'down'
      ? y(e.toY)
      : y(e.fromY);
  const back = e.arrow === 'down' ? tip - ARROW : tip + ARROW;
  return `M ${ax - ARROW} ${back} L ${ax} ${tip} L ${ax + ARROW} ${back}`;
}

export function GraphCell({
  row,
  width,
  head,
  onJump,
}: {
  row: GraphRow;
  width: number;
  head?: boolean;
  onJump?: (hash: string, toParent: boolean) => void;
}) {
  return (
    <svg class="log-graph" width={width} height={ROW_H} viewBox={`0 0 ${width} ${ROW_H}`} aria-hidden="true">
      {row.edges.map((e, i) => {
        const color = laneColor(e.color);
        const line = (
          <line
            x1={x(e.fromLane)}
            y1={y(e.fromY)}
            x2={x(e.toLane)}
            y2={y(e.toY)}
            stroke={color}
            stroke-width={2}
            // Dashed long edges: dash and gap both longer than the round line caps, so the caps do not blob.
            stroke-dasharray={e.dashed ? '3 3.5' : undefined}
            stroke-linecap="round"
          />
        );
        if (!e.arrow) return <g key={i}>{line}</g>;
        return (
          <g
            key={i}
            class="graph-arrow"
            onMouseDown={(ev) => ev.stopPropagation()}
            onClick={(ev) => {
              ev.stopPropagation();
              if (e.jump) onJump?.(e.jump, e.arrow === 'down');
            }}
          >
            <title>{e.arrow === 'down' ? t('Jump to Parent') : t('Jump to Child')}</title>
            <rect
              x={Math.min(x(e.fromLane), x(e.toLane)) - 5}
              y={0}
              width={Math.abs(x(e.toLane) - x(e.fromLane)) + 10}
              height={ROW_H}
              fill="transparent"
            />
            {line}
            <path
              d={arrowPath(e)}
              stroke={color}
              stroke-width={2}
              fill="none"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
          </g>
        );
      })}
      <circle cx={x(row.lane)} cy={ROW_H / 2} r={head ? R + 0.8 : R} fill={laneColor(row.color)} />
      {/* Hollow HEAD circle: the inner fill follows the row background (hover / selection / current branch). */}
      {head && <circle cx={x(row.lane)} cy={ROW_H / 2} r={R - 1.4} fill="var(--row-bg, var(--bg))" />}
    </svg>
  );
}

export function graphWidth(lanes: number) {
  return Math.max(1, lanes) * LANE + 6;
}
