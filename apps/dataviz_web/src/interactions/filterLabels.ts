import type { Scalar } from '../runtime/types';
import { tr } from '../uiText';
import { datePartText } from '../visuals/base/data';
import { slicerSavedId, slicerValuesId } from '../visuals/base/slicerIds';

const FILTER_SIGNS: Readonly<Record<string, string>> = {
  greater_than: ' >', greater_than_or_equals: ' ≥', less_than: ' <', less_than_or_equals: ' ≤', not_contains: ' ≠', not_equals: ' ≠', not_in: ' ≠',
};

const RELATIVE_UNITS: Readonly<Record<string, readonly [one: string, many: string, feminine: boolean, english: string]>> = {
  calendar_month: ['mes calendario', 'meses calendario', false, 'calendar month'],
  calendar_quarter: ['trimestre calendario', 'trimestres calendario', false, 'calendar quarter'],
  calendar_week_monday: ['semana de lunes a domingo', 'semanas de lunes a domingo', true, 'Monday–Sunday week'],
  calendar_week: ['semana calendario', 'semanas calendario', true, 'calendar week'],
  calendar_year: ['año calendario', 'años calendario', false, 'calendar year'],
  day: ['día', 'días', false, 'day'],
  month: ['mes', 'meses', false, 'month'],
  week: ['semana', 'semanas', true, 'week'],
  year: ['año', 'años', false, 'year'],
};

function relativeDateSummary([direction, count, unit, end]: readonly unknown[]): string {
  const [one, many, feminine, english] = RELATIVE_UNITS[String(unit)] ?? [String(unit), String(unit), false, String(unit)];
  if (direction === 'periods' && typeof count === 'number' && typeof end === 'number') {
    if (count === 0 && end === 0) {return relativeDateSummary(['this', 1, unit]);}
    if (end === -1) {return relativeDateSummary(['last', -count, unit]);}
    if (count === 1) {return relativeDateSummary(['next', end, unit]);}
    if (unit === 'day' && end === 0) {return relativeDateSummary(['last', 1 - count, unit]);}
    if (unit === 'day' && count === 0) {return relativeDateSummary(['next', end + 1, unit]);}
    const offset = (n: number) => n > 0 ? `+${n}` : String(n);
    if (count === end) {return tr(`${one} ${offset(count)}`, `${english} ${offset(count)}`);}
    return tr(`${many} ${offset(count)} a ${offset(end)}`, `${english}s ${offset(count)} to ${offset(end)}`);
  }
  if (direction === 'this') {
    return unit === 'day' ? tr('Hoy', 'Today') : tr(`${feminine ? 'Esta' : 'Este'} ${one}`, `This ${english}`);
  }
  const single = count === 1;
  const amount = single ? '' : `${String(count)} `;
  const start = `${direction === 'last' ? 'Últim' : 'Próxim'}${feminine ? 'a' : 'o'}${single ? '' : 's'}`;
  return tr(`${start} ${amount}${single ? one : many}`, `${direction === 'last' ? 'Last' : 'Next'} ${amount}${english}${single ? '' : 's'}`);
}

function filterSummary(field: string, operator: string, values: readonly unknown[], limit = values.length): string {
  if (operator === 'relative_date') {return relativeDateSummary(values);}
  const shown = values.slice(0, limit).map((value) => (value === null ? tr('(En blanco)', '(Blank)')
    : (datePartText(field, value as Scalar) ?? String(value)).replace(/T00:00:00(?:\.0+)?Z?$/, '')));
  const hidden = values.length > limit ? ` +${values.length - limit}` : '';
  return `${shown.join(operator === 'between' ? ' – ' : ', ')}${hidden}`;
}

export function activeFilterLabel(field: string, operator: string, values: readonly unknown[] = []): string {
  return `${field}${operator === 'relative_date' ? ':' : FILTER_SIGNS[operator] ?? ':'} ${filterSummary(field, operator, values)}`;
}

export function slicerShown(field: string, operator: string, values: readonly unknown[]): string {
  const present = values.filter((value): value is string | number | boolean => ['boolean', 'number', 'string'].includes(typeof value));
  if ((operator === 'equals' || operator === 'in') && present.length > 0 && present.length === values.length) {return slicerValuesId(present);}
  const [first = '', second = ''] = values.map(String);
  const bounds: Readonly<Record<string, [string, string]>> = {
    between: [first, second], greater_than_or_equals: [first, ''], less_than_or_equals: ['', first],
  };
  const range = bounds[operator];
  const sign = FILTER_SIGNS[operator]?.trim();
  return slicerSavedId(
    [sign, filterSummary(field, operator, values, 3)].filter(Boolean).join(' '),
    range?.every((bound) => !bound || /^\d{4}-\d{2}-\d{2}|^-?[\d.]+$/.test(bound)) ? range : undefined,
  );
}
