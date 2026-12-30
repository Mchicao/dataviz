import type { InterpretedVisual, ReferenceLineLook, Scalar } from '../../runtime/types';
import { AXIS_TEXT, formatDetail, maxOf, minOf, roleColumn, tr } from './chartPrimitives';
import { roleFormat } from './data';
import { isNumber } from './markPrimitives';
import { isOpaqueHex } from './surfaceContrast';

type Compute = ReferenceLineLook['compute'];

export interface DrawnLine {
  readonly color: string;
  readonly dash?: string;
  readonly hidden: boolean;
  readonly text: string;
  readonly value: number;
}

const DASHES: Partial<Record<string, string>> = { dashed: '6 4', dotted: '2 3' };

const nameOf = (compute: Compute): string => ({
  average: tr('Promedio', 'Average'),
  constant: tr('Constante', 'Constant'),
  max: tr('Máximo', 'Maximum'),
  median: tr('Mediana', 'Median'),
  min: tr('Mínimo', 'Minimum'),
  sum: tr('Suma', 'Sum'),
})[compute];

const total = (values: readonly number[]): number => values.reduce((sum, value) => sum + value, 0);

export function computedLine(compute: Compute, column: readonly Scalar[]): number | null {
  const values = column.filter(isNumber);
  if (values.length === 0 || compute === 'constant') {return null;}
  if (compute === 'average') {return total(values) / values.length;}
  if (compute === 'sum') {return total(values);}
  if (compute === 'max') {return maxOf(values);}
  if (compute === 'min') {return minOf(values);}
  const sorted = [...values].sort((left, right) => left - right);
  const middle = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 1 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2;
}

export const measuredColumn = (visual: InterpretedVisual, line: ReferenceLineLook) => (
  roleColumn(Object.values(visual.roles).find(({ ref }) => ref === line.measure))
);

function withLines(visual: InterpretedVisual, lines: readonly ReferenceLineLook[]): InterpretedVisual {
  return { ...visual, look: { ...visual.look, reference_lines: lines } };
}

export function settledLines(visual: InterpretedVisual, isPanel: boolean): InterpretedVisual {
  const lines = visual.look?.reference_lines;
  if (!lines?.some((line) => line.compute !== 'constant' && !isNumber(line.value))) {return visual;}
  return withLines(visual, lines.flatMap((line) => {
    if (line.compute === 'constant' || isNumber(line.value)) {return [line];}
    if (visual.row_limited) {return [];}
    if (line.scope === 'cell' || (line.scope === 'pane' && !isPanel)) {return [line];}
    const value = computedLine(line.compute, measuredColumn(visual, line));
    return value === null ? [] : [{ ...line, value }];
  }));
}

export function ownLines(panel: InterpretedVisual): InterpretedVisual {
  const lines = panel.look?.reference_lines;
  if (!lines) {return panel;}
  const refs = new Set(Object.values(panel.roles).map(({ ref }) => ref));
  return withLines(panel, lines.filter(({ axis_measure }) => !axis_measure || refs.has(axis_measure)));
}

export function drawnLine(visual: InterpretedVisual, line: ReferenceLineLook, value: number): DrawnLine {
  const ref = line.measure ?? line.axis_measure ?? '';
  const template = line.show_label === false ? '' : line.label ?? '';
  return {
    color: isOpaqueHex(line.color) ? line.color : AXIS_TEXT,
    dash: DASHES[line.style ?? ''],
    hidden: line.style === 'none',
    text: template.replaceAll('<Computation>', () => nameOf(line.compute)).replaceAll('<Value>', () => formatDetail(value, ref, roleFormat(visual, ref))),
    value,
  };
}

export function linesOn(visual: InterpretedVisual, axis: 'second' | 'value' | 'x'): DrawnLine[] {
  return (visual.look?.reference_lines ?? []).flatMap((line) => (
    (line.axis ?? 'value') === axis && isNumber(line.value) ? [drawnLine(visual, line, line.value)] : []
  ));
}

interface ReferenceLinesProps {
  readonly at: (value: number) => number;
  readonly end: number;
  readonly fontSize: number;
  readonly lines?: readonly DrawnLine[];
  readonly start: number;
  readonly upright?: boolean;
  readonly width?: number;
}

export function ReferenceLines({ at, end, fontSize, lines = [], start, upright = false, width = Infinity }: ReferenceLinesProps) {
  const drawn = lines.map((line, index) => {
    const place = at(line.value);
    const room = line.text.length * fontSize * 0.58 + 6;
    const label = upright
      ? { textAnchor: place + room > width ? 'end' as const : 'start' as const, x: place + (place + room > width ? -4 : 4), y: start + fontSize }
      : { textAnchor: 'end' as const, x: end - 2, y: place - 4 < fontSize ? place + fontSize + 2 : place - 4 };
    return (
      <g data-reference-line={line.value} key={index} pointerEvents="none">
        {!line.hidden && <line {...(upright ? { x1: place, x2: place, y1: start, y2: end } : { x1: start, x2: end, y1: place, y2: place })} stroke={line.color} strokeDasharray={line.dash} strokeWidth="1.5" />}
        {line.text && <text {...label} fill={AXIS_TEXT} fontSize={fontSize} fontWeight="600" paintOrder="stroke" stroke="#ffffff" strokeWidth="3">{line.text}</text>}
      </g>
    );
  });
  return <>{drawn}</>;
}
