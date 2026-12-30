import type { InterpretedVisual, Scalar } from '../../runtime/types';
import { dateValue, monthOrdinal, roleColumn, roleLabel, withoutMidnight } from './chartPrimitives';
import { familyRoles, isBlank, isField } from './markPrimitives';

export const PERIOD_REF = 'field:__period';
const YEAR = /^(?:FY ?)?\d{4}$/i;
const QUARTER = /^(?:(?:FY ?)?\d{4} )?(?:Q|Qtr |T)[1-4]$/i;
const SPLIT_FAMILY = /^(?:color|series)(?:_\d+)?$/;

const COARSE_TO_FINE: readonly Part[] = ['year', 'quarter', 'month', 'day', 'date'];

type Part = 'date' | 'day' | 'month' | 'quarter' | 'year';
type OnSelect = (ref: string, value: string | number, row: number) => readonly [string, string | number, number] | undefined;

export interface AxisLevels {
  readonly select?: OnSelect;
  readonly visual: InterpretedVisual;
}

function partOf(ref: string, values: readonly Scalar[]): Part | undefined {
  const known = values.filter((value) => !isBlank(value));
  const every = (test: (value: Scalar) => boolean): boolean => known.length > 0 && known.every(test);
  if (every((value) => YEAR.test(String(value)))) {return 'year';}
  if (every((value) => QUARTER.test(String(value)))) {return 'quarter';}
  if (every((value) => monthOrdinal(value) !== null)) {return 'month';}
  if (every((value) => dateValue(value) !== null)) {return 'date';}
  if (/\(quarter\)$/i.test(ref) && every((value) => [1, 2, 3, 4].includes(Number(value)))) {return 'quarter';}
  return /\bday\b/i.test(ref) && every((value) => Number(value) >= 1 && Number(value) <= 31) ? 'day' : undefined;
}

function levelText(values: readonly Scalar[], parts: readonly (Part | undefined)[]): string | null {
  const shown = values.flatMap((value, level) => (isBlank(value) ? [] : [{ part: parts[level], text: parts[level] === 'quarter' && typeof value === 'number' ? `Q${value}` : withoutMidnight(String(value)) }]));
  const dated = parts.every(Boolean);
  const kept = shown.filter(({ part, text }, level) => !shown.slice(level + 1).some((deeper) => (
    deeper.part === 'date' || (dated && deeper.text.includes(text)) || (part === 'quarter' && deeper.part === 'month')
      || (deeper.part === 'month' && (monthOrdinal(deeper.text) ?? 0) >= 12)
  )));
  return kept.length > 0 ? kept.map(({ text }) => text).join(dated ? ' ' : ' / ') : null;
}

export function axisLevels(visual: InterpretedVisual, groupsTwoNames: boolean, nestedNames = false): AxisLevels | null {
  const levels = familyRoles(visual, ['x_axis'], isField);
  if (levels.length < 2) {return null;}
  const columns = levels.map(roleColumn);
  const parts = levels.map((role, level) => partOf(role.ref, columns[level]));
  const ranks = parts.map((part) => (part ? COARSE_TO_FINE.indexOf(part) : -1));
  if (!visual.clustered_measures && !(nestedNames && parts.every((part) => !part))
    && ranks.some((rank, level) => rank <= (ranks[level - 1] ?? -1))) {return null;}
  const split = Object.entries(visual.roles).some(([name, role]) => SPLIT_FAMILY.test(name) && isField(role));
  if (!parts.every(Boolean) && (parts.at(-1) || (groupsTwoNames && levels.length === 2 && !split))) {return null;}
  const joined = columns[0].map((_, row) => levelText(columns.map((column) => column[row]), parts));
  const labels = visual.clustered_measures ? joined : joined.map((label) => label?.replace(/^(\d{4}) (Q[1-4])$/, '$1-$2') ?? null);
  const tuples = labels.map((_, row) => JSON.stringify(columns.map((column) => column[row] ?? null)));
  const captions = new Map<string | null, string>();
  const ambiguous = new Set<string | null>();
  labels.forEach((label, row) => {
    if (captions.has(label) && captions.get(label) !== tuples[row]) {ambiguous.add(label);}
    captions.set(label, tuples[row]);
  });
  const display = new Map<string, string | null>();
  tuples.forEach((tuple, row) => {
    if (display.has(tuple)) {return;}
    let label = labels[row];
    if (ambiguous.has(label)) {
      label = columns.map((column) => JSON.stringify(column[row] ?? null)).join(' / ');
      while (captions.has(label)) {label = `[${label}]`;}
      captions.set(label, tuple);
    }
    display.set(tuple, label);
  });
  const periods = display.size;
  const exact = columns.findIndex((column) => new Set(tuples.map((tuple, row) => JSON.stringify([tuple, column[row]]))).size === periods
    && new Set(column).size === periods);
  const own = Object.entries(visual.roles).filter(([, role]) => !levels.includes(role) && !levels.some(({ ref }) => ref === role.ref));
  return {
    select: exact === -1 ? undefined : (ref, value, row) => {
      if (ref !== PERIOD_REF) {return [ref, value, row];}
      const chosen = columns[exact][row];
      return typeof chosen === 'string' || typeof chosen === 'number' ? [levels[exact].ref, chosen, row] : undefined;
    },
    visual: {
      ...visual,
      role_labels: { ...visual.role_labels, [PERIOD_REF]: levels.map(({ ref }) => roleLabel(visual, ref)).join(' · ') },
      roles: {
        ...Object.fromEntries(own),
        x_axis: { data: tuples.map((tuple) => display.get(tuple) ?? null), ref: PERIOD_REF, tupleKeys: tuples },
        ...(exact !== -1 && { axis_level: levels[exact] }),
      },
    },
  };
}
