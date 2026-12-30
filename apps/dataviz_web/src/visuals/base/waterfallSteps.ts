import { numericOf, tr } from './chartPrimitives';
import type { InterpretedVisual, Scalar } from '../../runtime/types';

const SHOWN_CHANGES = 5;

interface Cell {
  readonly i: number;
  readonly muted?: boolean;
  readonly selected?: boolean;
  readonly series: Scalar;
  readonly x: Scalar;
  readonly y: Scalar;
}

export interface Step {
  readonly role: 'change' | 'other' | 'total';
  readonly row: number;
}

export type Stepped<P extends Cell> = P & { step?: Step };

function totalDirection(visual: InterpretedVisual, valueRef: string): number {
  const { select, sort_by: sorts } = (visual.query ?? {}) as { select?: { alias?: string; expression?: unknown }[]; sort_by?: { direction?: string; expression?: unknown }[] };
  const value = select?.find(({ alias }) => valueRef.endsWith(`:${alias}`));
  const sort = sorts?.[0];
  if (!value || !sort || JSON.stringify(sort.expression) !== JSON.stringify(value.expression)) {return 0;}
  return sort.direction === 'desc' ? -1 : 1;
}

export function breakdownSteps<P extends Cell>(visual: InterpretedVisual, valueRef: string, cells: readonly P[], textOf: (x: Scalar) => string): Stepped<P>[] | null {
  const groups = new Map<Scalar, P[]>();
  for (const cell of cells) {
    const group = groups.get(cell.x);
    if (group) {group.push(cell);} else {groups.set(cell.x, [cell]);}
  }
  if (!visual.roles.series?.ref.startsWith('field:') || groups.size < 2) {return null;}
  const sum = (group: readonly P[]) => group.reduce((total, cell) => total + numericOf(cell.y), 0);
  const direction = totalDirection(visual, valueRef);
  const stages = [...groups.values()];
  if (direction) {stages.sort((left, right) => (sum(left) - sum(right)) * direction);}
  const steps: Stepped<P>[] = [];
  const add = (sources: readonly P[], values: Pick<Cell, 'series' | 'x' | 'y'>, step: Step) => {
    steps.push({ ...sources[0], ...values, i: steps.length, muted: sources.every(({ muted }) => muted), selected: sources.some(({ selected }) => selected), step });
  };
  stages.forEach((stage, index) => {
    const [first] = stage;
    add(stage, { series: null, x: first.x, y: sum(stage) }, { role: 'total', row: first.i });
    const next = stages[index + 1];
    if (!next) {return;}
    const x = `${textOf(first.x)} → ${textOf(next[0].x)}`;
    const changes = new Map<Scalar, { sources: P[]; y: number }>();
    for (const [group, sign] of [[stage, -1], [next, 1]] as const) {
      for (const cell of group) {
        const change = changes.get(cell.series) ?? { sources: [], y: 0 };
        change.sources.push(cell);
        change.y += sign * numericOf(cell.y);
        changes.set(cell.series, change);
      }
    }
    const ranked = [...changes].filter(([, { y }]) => y !== 0).sort(([, left], [, right]) => Math.abs(right.y) - Math.abs(left.y));
    for (const [series, { sources, y }] of ranked.slice(0, SHOWN_CHANGES).sort(([, left], [, right]) => right.y - left.y)) {
      add(sources, { series, x, y }, { role: 'change', row: sources[0].i });
    }
    const rest = ranked.slice(SHOWN_CHANGES).map(([, change]) => change);
    if (rest.length > 0) {
      add(rest.flatMap(({ sources }) => sources), { series: tr('Otros', 'Other'), x, y: rest.reduce((total, { y }) => total + y, 0) }, { role: 'other', row: -1 });
    }
  });
  return steps;
}
