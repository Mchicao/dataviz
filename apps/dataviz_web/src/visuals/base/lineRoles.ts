import type { InterpretedVisual, Scalar } from '../../runtime/types';
import { dateValue, isRatioRef, monthOrdinal, roleColumn, roleLabel, tr } from './chartPrimitives';
import { datePartText, roleFormat } from './data';
import { MEASURE_NAMES_REF, measuresOn } from './measurePanels';

export interface LineRoles {
  readonly visual: InterpretedVisual;
  readonly select: (ref: string, value: string | number, row: number) => readonly [string, string | number, number] | undefined;
}

const VALUE_REF = 'measure:Value';
const isSplit = (name: string): boolean => /^(?:color|series)(?:_\d+)?$/.test(name);

export function dateRanks(ref: string, values: readonly Scalar[]): (number | null)[] | null {
  const ranks = values.map((value) => dateValue(value) ?? (datePartText(ref, value) === undefined ? monthOrdinal(value) : Number(value)));
  return ranks.some((rank) => rank !== null) && values.every((value, index) => value === null || ranks[index] !== null) ? ranks : null;
}

function datesOnAxis(visual: InterpretedVisual): LineRoles | null {
  const { x_axis: split, x_axis_2: dates, ...rest } = visual.roles;
  if (!split?.ref.startsWith('field:') || !dates?.ref.startsWith('field:')
    || Object.entries(rest).some(([name, role]) => role.ref.startsWith('field:') && (isSplit(name) || name === 'category'))
    || measuresOn(visual, 'y_axis').length > 1 || dateRanks(split.ref, roleColumn(split))) {return null;}
  const ranks = dateRanks(dates.ref, roleColumn(dates));
  if (!ranks) {return null;}
  const order = ranks.map((_, row) => row).sort((left, right) => (ranks[left] ?? Infinity) - (ranks[right] ?? Infinity) || left - right);
  const roles = Object.fromEntries(Object.entries({ ...rest, series: split, x_axis: dates }).map(([name, role]) => {
    const column = roleColumn(role);
    return [name, { ...role, data: order.map((row) => column[row] ?? null) }];
  }));
  return { select: (ref, value, row) => [ref, value, order[row] ?? row], visual: { ...visual, roles } };
}

function measuresOnAxis(visual: InterpretedVisual): LineRoles | null {
  const rank = (name: string): number => Number(/_(\d+)$/.exec(name.slice('y_axis'.length))?.[1] ?? 1);
  const measures = measuresOn(visual, 'y_axis').sort(([left], [right]) => rank(left) - rank(right));
  const fields = Object.entries(visual.roles).filter(([, role]) => role.ref.startsWith('field:'));
  const format = roleFormat(visual, measures[0]?.[1].ref);
  if (visual.clustered_measures || measures.length < 2 || fields.length > 1 || fields.some(([name]) => !isSplit(name))
    || measures.some(([, { ref }]) => (roleFormat(visual, ref) ?? '') !== (format ?? '') || (!format && isRatioRef(ref)))) {return null;}
  const columns = measures.map(([, role]) => roleColumn(role));
  const rows = Math.max(...columns.map((column) => column.length));
  const every = <T,>(read: (measure: number, row: number) => T): T[] => measures.flatMap((_, measure) => Array.from({ length: rows }, (_unused, row) => read(measure, row)));
  const split = fields[0]?.[1];
  const names = roleColumn(split);
  return {
    select: (_ref, _value, row) => {
      const name = names[row % rows];
      return split && (typeof name === 'string' || typeof name === 'number') ? [split.ref, name, row % rows] : undefined;
    },
    visual: {
      ...visual,
      role_formats: format ? { ...visual.role_formats, [VALUE_REF]: format } : visual.role_formats,
      role_labels: { ...visual.role_labels, [MEASURE_NAMES_REF]: tr('Medida', 'Measure'), [VALUE_REF]: tr('Valor', 'Value') },
      roles: {
        ...(split && { series: { ...split, data: every((_, row) => names[row] ?? null) } }),
        x_axis: { data: every((measure) => roleLabel(visual, measures[measure][1].ref)), ref: MEASURE_NAMES_REF },
        y_axis: { data: every((measure, row) => columns[measure][row] ?? null), ref: VALUE_REF },
      },
    },
  };
}

export function lineRoles(visual: InterpretedVisual, variant: string): LineRoles | null {
  return variant === 'line' || variant === 'area' ? datesOnAxis(visual) ?? measuresOnAxis(visual) : null;
}
