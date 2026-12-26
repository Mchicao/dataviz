
import type { InterpretedVisual, QueryResult, QueryResults, Row, Scalar } from '../../runtime/types';

export const CARD_VALUE_ROLES = ['value', 'y_axis', 'label', 'x_axis', 'size'] as const;

export function columnForRef(ref: string, data: QueryResult | undefined): Scalar[] {
  if (data === null || data === undefined) {return [];}
  if (typeof data === 'number' || typeof data === 'string' || typeof data === 'boolean') {return [data];}
  if (Array.isArray(data)) {
    if (data.length === 0) {return [];}
    const first = data[0];
    if (first === null || typeof first !== 'object') {return data as Scalar[];}
    const col = (ref.split('.').pop() ?? '').trim();
    return (data as Row[]).map((row) => {
      if (row === null) {return null;}
      if (col && col in row) {return row[col];}
      const firstVal = Object.values(row)[0];
      return firstVal === undefined ? null : firstVal;
    });
  }
  return [];
}

const TIMESTAMP = /^(\d{4}-\d{2}-\d{2})[T ](\d{2}:\d{2})(:\d{2})?(?:\.\d+)?(?:Z|\+00:?00)?$/;

export const dateText = (text: string): string => text.replace(TIMESTAMP, (_, day: string, minute: string, second = ':00') => (
  second === ':00' ? minute === '00:00' ? day : `${day} ${minute}` : `${day} ${minute}${second}`
));
const DATE_PART_REF = /\((year|quarter|month|week|weekday|day)\)$/i;
const YEAR_REF = /^field:.*(?:year|año)$/i;

export function datePartText(ref: string, value: Scalar, month: 'long' | 'short' = 'long'): string | undefined {
  const part = DATE_PART_REF.exec(ref)?.[1].toLowerCase();
  if (typeof value !== 'number' || !Number.isInteger(value) || !(part || (YEAR_REF.test(ref) && value > 999 && value < 10_000))) {return undefined;}
  return part === 'month' && value >= 1 && value <= 12
    ? new Intl.DateTimeFormat(globalThis.document?.documentElement.lang || 'es', { month, timeZone: 'UTC' }).format(Date.UTC(2000, value - 1))
    : String(value);
}

export function shownRows(data: QueryResults | undefined): number {
  return Math.max(0, ...Object.values(data ?? {}).map((column) => (Array.isArray(column) ? column.length : 0)));
}

export function scalarForRef(ref: string, data: QueryResult | undefined): Scalar {
  const col = columnForRef(ref, data);
  return col.length > 0 ? col[0] : null;
}

const SECTION = /^([^#0]*)([#,0]+?)(?:\.([#0]+))?(,*)([^#0]*)$/;

const literal = (text: string): string => text.replace(
  /"([^"]*)"|\\(.)|\[[^\]]*\]|[_*].?/g,
  (_match, quoted: string, escaped: string) => quoted ?? escaped ?? '',
);

function sectionFormatter(section: string, compact: boolean): ((value: number) => string) | undefined {
  const match = SECTION.exec(section);
  if (!match || /e[+-]|\?/i.test(section)) {return undefined;}
  const [, head, integer, fraction = '', commas = '', tail] = match;
  const { format } = new Intl.NumberFormat('en-US', compact && !commas
    ? { maximumFractionDigits: 1, notation: 'compact' }
    : {
        maximumFractionDigits: fraction.length,
        minimumFractionDigits: fraction.replaceAll('#', '').length,
        minimumIntegerDigits: integer.replace(/[^0]/g, '').length || 1,
        useGrouping: integer.includes(','),
      });
  const scale = (section.replace(/"[^"]*"/g, '').includes('%') ? 100 : 1) / 1000 ** commas.length;
  return (value) => `${literal(head)}${format(Number((Math.abs(value) * scale).toPrecision(15)))}${literal(tail)}`;
}

function patternValue(value: number, fmt: string, compact: boolean): string {
  const sections = fmt.split(';');
  const index = value < 0 && sections.length > 1 ? 1 : value === 0 && sections.length > 2 ? 2 : 0;
  const apply = sectionFormatter(sections[index], compact);
  return apply
    ? `${index === 0 && value < 0 ? '-' : ''}${apply(value)}`
    : index === 0 ? value.toLocaleString('en-US') : literal(sections[index]);
}

export function formatAxisValue(value: number, fmt: string): string {
  return Math.abs(value) >= 1e15 ? value.toExponential(1) : patternValue(value, fmt, Math.abs(value) >= 10_000);
}

export function formatScalar(value: Scalar, ref?: string, fmt?: string | null): string {
  if (value === null || value === undefined) {return '\u2014';}
  const datePart = ref && datePartText(ref, value);
  if (datePart) {return datePart;}
  const s = typeof value === 'string' ? value.trim() : null;
  const n = typeof value === 'number' ? value : (s && /^-?\d+(\.\d+)?$/.test(s) ? Number(s) : null);
  if (n === null || !Number.isFinite(n)) {return dateText(String(value));}
  if (fmt) {return patternValue(n, fmt, false);}
  if (ref && /(%|margin|ratio)/i.test(ref) && Math.abs(n) <= 1) {
    return `${(n * 100).toLocaleString('en-US', { maximumFractionDigits: 1 })}%`;
  }
  return n.toLocaleString('en-US');
}

export function roleFormat(visual: InterpretedVisual, ref: string | undefined): string | null | undefined {
  return visual.role_formats?.[ref ?? ''] ?? visual.format_string;
}

export function getRole(
  visual: InterpretedVisual,
  names: readonly string[],
): { ref: string; data: QueryResult | undefined } | undefined {
  const byName = new Map(Object.entries(visual.roles));
  for (const n of names) {
    const r = byName.get(n);
    if (r) {return r;}
  }
  for (const r of byName.values()) {return r;}
  return undefined;
}
