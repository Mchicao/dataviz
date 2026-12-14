
import type { InterpretedVisual, QueryResult, Row, Scalar } from '../../runtime/types';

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
        useGrouping: integer.includes(','),
      });
  const scale = (section.replace(/"[^"]*"/g, '').includes('%') ? 100 : 1) / 1000 ** commas.length;
  return (value) => `${literal(head)}${format(Math.abs(value) * scale)}${literal(tail)}`;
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
  return patternValue(value, fmt, Math.abs(value) >= 10_000);
}

export function formatScalar(value: Scalar, ref?: string, fmt?: string | null): string {
  if (value === null || value === undefined) {return '\u2014';}
  const s = typeof value === 'string' ? value.trim() : null;
  const n = typeof value === 'number' ? value : (s && /^-?\d+(\.\d+)?$/.test(s) ? Number(s) : null);
  if (n === null || !Number.isFinite(n)) {return String(value);}
  if (fmt) {return patternValue(n, fmt, false);}
  if (ref && /(%|margin|ratio)/i.test(ref) && Math.abs(n) <= 1) {
    return `${(n * 100).toLocaleString('en-US', { maximumFractionDigits: 1 })}%`;
  }
  return n.toLocaleString('en-US');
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
