import type { InterpretedVisual, Scalar } from '../../runtime/types';
import { dateOrder } from './chartPrimitives';
import { datePartText } from './data';

type Direction = 'asc' | 'desc';
interface SortKey { direction?: string; expression?: unknown }

const QUARTER = /^(?:\d{4}-)?[QT][1-4]$/i;
const DAY_OR_MONTH = /^\d{4}-\d{2}(?:-\d{2}(?:[T ][\d:.]+Z?)?)?$/;

function plannedDirection(visual: InterpretedVisual, ref: string): Direction | null {
  const { group_by: groups, select, sort_by: sorts } = (visual.query ?? {}) as {
    group_by?: unknown[]; select?: { alias?: string; expression?: unknown }[]; sort_by?: SortKey[];
  };
  if (!Array.isArray(sorts) || sorts.length === 0) {return 'asc';}
  const known = new Set((Array.isArray(groups) ? groups : []).map((group) => JSON.stringify(group)));
  const alias = ref.slice(ref.indexOf(':') + 1);
  const own = JSON.stringify(select?.find((item) => item.alias === alias)?.expression);
  const keys = sorts.map(({ expression }) => JSON.stringify(expression));
  const at = keys.indexOf(own);
  if (at === -1) {return keys.every((key) => known.has(key)) ? 'asc' : null;}
  if (at > 0 && !known.has(keys[at - 1])) {return null;}
  return sorts[at].direction === 'desc' ? 'desc' : 'asc';
}

export function axisOrder(visual: InterpretedVisual, ref: string, values: readonly Scalar[]): number[] {
  const indexes = values.map((_, index) => index);
  const direction = plannedDirection(visual, ref);
  if (direction === null) {return indexes;}
  const known = values.filter((value) => value !== null);
  const isPart = known.length > 0 && known.every((value) => datePartText(ref, value) !== undefined);
  const isLabel = known.length > 0 && ['quarter', 'date'].some((kind) => known.every((value) => (
    typeof value === 'string' && (kind === 'quarter' ? QUARTER : DAY_OR_MONTH).test(value)
  )));
  if (!isPart && !isLabel) {return direction === 'asc' ? dateOrder(values) : indexes;}
  const sign = direction === 'asc' ? 1 : -1;
  return indexes.sort((left, right) => {
    const [a, b] = [values[left], values[right]];
    if (a === b) {return left - right;}
    if (a === null || b === null) {return a === null ? sign : -sign;}
    return a < b ? -sign : sign;
  });
}
