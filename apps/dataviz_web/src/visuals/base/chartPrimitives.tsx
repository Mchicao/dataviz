import React from 'react';
import type { InterpretedRole, InterpretedVisual, Scalar } from '../../runtime/types';
import { columnForRef, dateText, formatAxisValue, formatScalar } from './data';
import { FALLBACK_PLOT, useMeasuredSize } from './measuredSize';
import { markTooltip } from './markTooltip';
import { displayTitle } from './title';
import { tr, uiLang } from '../../uiText';

export { FALLBACK_PLOT, tr, uiLang, useMeasuredSize };

export const AXIS_TEXT = 'var(--dv-axis-text, #6b7784)';
export const GRID_COLOR = 'var(--dv-grid, #e2e7ec)';
export const ACCENT_COLOR = 'var(--dv-accent, #4e79a7)';

export function typeScaleFor(width: number, height: number): number {
  return Math.min(1.25, Math.max(0.9, Math.min(width / FALLBACK_PLOT.width, height / FALLBACK_PLOT.height)));
}

const HEADING_LINE = 1.35;
const headingFont = (typeScale: number): number => Math.max(11, 13 * typeScale);
const frameGap = (typeScale: number): number => Math.max(4, Math.round(5 * typeScale));

export function visualSid(name: string): string {
  return `dv-${name.replaceAll(/[^a-zA-Z0-9_-]/g, '_')}`;
}

export function useVisualMeta(visual: { name: string; title: string | null }) {
  const frame = useMeasuredSize();
  const typeScale = typeScaleFor(frame.width, frame.height);
  const heading = frame.measured ? headingFont(typeScale) * HEADING_LINE + frameGap(typeScale) : 0;
  return {
    height: Math.max(24, frame.height - heading),
    ref: frame.ref,
    sid: visualSid(visual.name),
    title: displayTitle(visual.title ?? '', visual.name),
    typeScale,
    width: frame.width,
  };
}

export function roleByNames(
  roles: Record<string, InterpretedRole>,
  names: readonly string[],
  prefix?: string,
): InterpretedRole | undefined {
  for (const name of names) {
    const role = roles[name];
    if (role && (!prefix || role.ref.startsWith(prefix))) {return role;}
  }
  return undefined;
}

export function roleColumn(role: InterpretedRole | undefined): Scalar[] {
  return role ? columnForRef(role.ref, role.data) : [];
}

export function selectAttrs(
  onSelect: (() => void) | undefined,
  label: Scalar,
  withKeyboard = true,
): Record<string, unknown> {
  if (!onSelect) {return {};}
  return {
    'aria-label': `${tr('Seleccionar', 'Select')} ${String(label)}`,
    onClick: onSelect,
    ...(withKeyboard
      ? {
          onKeyDown: (e: React.KeyboardEvent) => {
            if (e.key === 'Enter' || e.key === ' ') {onSelect();}
          },
        }
      : {}),
    role: 'button',
    style: { cursor: 'pointer' },
    tabIndex: 0,
  };
}

function frameStyle(typeScale: number): React.CSSProperties {
  return {
    backgroundColor: 'var(--dv-card-bg, #ffffff)',
    border: '1px solid var(--dv-card-border, #d8e0e7)',
    borderRadius: 6,
    boxShadow: 'var(--dv-card-shadow, 0 1px 2px rgba(0,0,0,0.04))',
    boxSizing: 'border-box',
    display: 'flex',
    flexDirection: 'column',
    gap: `${frameGap(typeScale)}px`,
    height: '100%',
    minHeight: 0,
    minWidth: 0,
    overflow: 'hidden',
    padding: `${Math.max(8, Math.round(10 * typeScale))}px`,
    width: '100%',
  };
}

function headingStyle(typeScale: number): React.CSSProperties {
  return {
    alignItems: 'center',
    display: 'flex',
    flex: '0 0 auto',
    fontSize: `${headingFont(typeScale)}px`,
    fontWeight: 600,
    gap: '0.5rem',
    justifyContent: 'space-between',
    lineHeight: HEADING_LINE,
    margin: 0,
    minWidth: 0,
    overflow: 'hidden',
    whiteSpace: 'nowrap',
  };
}

const headingTitleStyle: React.CSSProperties = {
  minWidth: 0,
  overflow: 'hidden',
  textOverflow: 'ellipsis',
};

const chartStyle: React.CSSProperties = {
  display: 'block',
  flex: '1 1 auto',
  minHeight: 0,
  minWidth: 0,
};

interface ChartFrameProps {
  sid: string;
  title: string;
  className: string;
  typeScale: number;
  width: number;
  height: number;
  desc: string;
  svgTitle?: string;
  note?: string;
  sectionProps?: Record<string, string | number>;
  children: React.ReactNode;
  ref: React.Ref<HTMLElement>;
}

export function ChartFrame({
  sid,
  title,
  className,
  typeScale,
  width,
  height,
  desc,
  note,
  sectionProps,
  children,
  ref,
}: ChartFrameProps): React.ReactElement {
  return (
    <section className={className} ref={ref} style={frameStyle(typeScale)} {...sectionProps}>
      <h3 id={`${sid}-heading`} style={headingStyle(typeScale)}>
        <span style={headingTitleStyle}>{title}</span>
        {note ? <span className="dv-density-note">{note}</span> : null}
      </h3>
      <svg
        width="100%"
        height="100%"
        viewBox={`0 0 ${width} ${height}`}
        role="img"
        style={chartStyle}
        aria-labelledby={`${sid}-title ${sid}-desc`}
        {...markTooltip}
      >
        <title id={`${sid}-title`}>{title}</title>
        <desc id={`${sid}-desc`}>{desc}</desc>
        {children}
      </svg>
    </section>
  );
}

export function refNames(refs: string): string {
  return refs.replaceAll(/\b(?:field|measure|parameter):/g, '').replaceAll(/\bCalculation_\d{6,}\w*/g, '').trim();
}

export function roleLabel(visual: InterpretedVisual, ref: string | undefined): string {
  return visual.role_labels?.[ref ?? ''] ?? refNames(ref ?? '');
}

export function chartSummary(kind: string, ref: string, count: number, range: string): string {
  return `${[kind, refNames(ref)].filter(Boolean).join(': ')}, ${count} ${tr('elementos', 'items')}, ${range}`;
}

export function EmptyVisual({
  sid,
  title,
  className,
  reason = tr('la consulta no devolvió valores', 'the query returned no values'),
  detail = '',
  ref,
  typeScale,
}: {
  sid: string;
  title: string;
  className: string;
  reason?: string;
  detail?: string;
  typeScale: number;
  ref: React.Ref<HTMLElement>;
}): React.ReactElement {
  return (
    <section
      className={`${className} ${className}--empty`}
      ref={ref}
      role="img"
      aria-labelledby={`${sid}-title ${sid}-desc`}
      style={{
        ...frameStyle(typeScale),
        alignItems: 'center',
        justifyContent: 'center',
        textAlign: 'center',
      }}
    >
      <span id={`${sid}-title`} style={{ color: 'var(--dv-card-title, #64748b)', fontSize: `${Math.max(10, 12 * typeScale)}px`, fontWeight: 500 }}>
        {title}: {reason}
      </span>
      <span id={`${sid}-desc`} style={{ color: '#94a3b8', fontSize: `${Math.max(9, 10 * typeScale)}px` }}>
        {detail}
      </span>
    </section>
  );
}

export function niceStep(value: number): number {
  if (!(value > 0)) {return 1;}
  const power = 10 ** Math.floor(Math.log10(value));
  const fraction = value / power;
  return (fraction <= 1 ? 1 : fraction <= 2 ? 2 : fraction <= 5 ? 5 : 10) * power;
}

export function niceMax(value: number): number {
  if (!Number.isFinite(value) || value <= 0) {return 1;}
  const step = niceStep(value / 5);
  return Math.ceil(value / step) * step;
}

export function axisScale(
  top: number,
  bottom: number,
  tickCount: number,
  legacyMax?: number,
): { max: number; min: number; ticks: number[] } {
  if (bottom >= 0 && legacyMax !== undefined) {
    return { max: legacyMax, min: 0, ticks: Array.from({ length: tickCount }, (_, i) => (legacyMax * i) / (tickCount - 1)) };
  }
  const hi = Math.max(top, 0);
  const step = niceStep((hi - bottom) / (tickCount - 1));
  const min = Math.floor(bottom / step + 1e-6) * step;
  const max = hi === 0 && bottom === 0 ? step : Math.max(0, Math.ceil(hi / step - 1e-6) * step);
  return { max, min, ticks: Array.from({ length: Math.round((max - min) / step) + 1 }, (_, i) => Number((min + i * step).toPrecision(15))) };
}

export function isRatioRef(ref: string): boolean {
  return /(discount|percent|percentage|share|ratio|margin|%)/i.test(ref);
}

export function formatAxis(value: number, ref: string, fmt?: string | null): string {
  if (!fmt && isRatioRef(ref)) {return `${Math.round(value * 100)}%`;}
  if (fmt || /(sales|revenue|amount|cost)/i.test(ref)) {return formatAxisValue(value, fmt ?? '$#,##0');}
  if (Math.abs(value) >= 100_000) {return formatAxisValue(value, '#,##0');}
  return formatScalar(Math.abs(value) >= 100 ? Math.round(value) : value);
}

export function formatDetail(value: number, ref: string, fmt?: string | null): string {
  return fmt ? formatScalar(value, undefined, fmt) : formatAxis(value, ref);
}

const MONTH_LABELS_EN = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const MONTH_LABELS_ES = ['Ene', 'Feb', 'Mar', 'Abr', 'May', 'Jun', 'Jul', 'Ago', 'Sep', 'Oct', 'Nov', 'Dic'];
const monthLabels = () => uiLang() === 'en' ? MONTH_LABELS_EN : MONTH_LABELS_ES;

const DATE_LABEL = /^\d{4}-(?:Q[1-4]|\d{2}(?:-\d{2}(?:[T ][\d:.]+Z?)?)?)$/;

export const withoutMidnight = (label: string): string => dateText(label);

const monthNumbers = (() => {
  let numbers: Map<string, number> | undefined;
  return () => {
    numbers ??= new Map(['en', 'es'].flatMap((language) => {
      const long = new Intl.DateTimeFormat(language, { month: 'long', timeZone: 'UTC' });
      return (language === 'en' ? MONTH_LABELS_EN : MONTH_LABELS_ES).flatMap((label, month): [string, number][] => (
        [[label.toLowerCase(), month], [long.format(Date.UTC(2000, month)).toLowerCase(), month]]
      ));
    }));
    return numbers;
  };
})();

export function monthOrdinal(value: Scalar): number | null {
  const [, before, name, after] = typeof value === 'string' ? /^(\d{4})?[ -]?([a-z]{3,})\.?[ -]?(\d{4})?$/i.exec(value.trim()) ?? [] : [];
  const year = before ?? after;
  if (!name || (before && after)) {return null;}
  const month = monthNumbers().get(name.toLowerCase());
  return month === undefined ? null : Number(year ?? 0) * 12 + month;
}

function inCalendarCycle(months: readonly (number | null)[]): boolean {
  const runs = [...new Set(months)].filter((month) => month !== null);
  const descents = runs.filter((month, index) => index > 0 && month < runs[index - 1]).length;
  return descents === 0 || (descents === 1 && runs[runs.length - 1] < runs[0]);
}

export function dateOrder(values: readonly Scalar[]): number[] {
  const indexes = values.map((_, index) => index);
  const known = values.filter((value) => value !== null);
  if (known.length > 0 && known.every((value) => monthOrdinal(value) !== null)) {
    const months = values.map(monthOrdinal);
    return months.every((month) => (month ?? 0) < 12) && inCalendarCycle(months) ? indexes
      : indexes.sort((left, right) => (months[left] ?? Infinity) - (months[right] ?? Infinity) || left - right);
  }
  if (known.length === 0 || !known.every((value) => typeof value === 'string' && DATE_LABEL.test(value))) {return indexes;}
  return indexes.sort((left, right) => {
    const a = values[left];
    const b = values[right];
    if (a === b) {return left - right;}
    if (a === null || b === null) {return a === null ? 1 : -1;}
    return a < b ? -1 : 1;
  });
}

export function dateValue(value: Scalar): number | null {
  if (typeof value !== 'string' || !/^\d{4}-\d{2}-\d{2}/.test(value) || !DATE_LABEL.test(value)) {return null;}
  const time = Date.parse(value.length > 10 && !value.endsWith('Z') ? `${value.replace(' ', 'T')}Z` : value);
  return Number.isFinite(time) ? time : null;
}

export function compactCategoryLabels(labels: readonly Scalar[]): Scalar[] {
  const days = labels.map((label) => (typeof label === 'string' ? /^(\d{4})-(\d{2})-(\d{2})$/.exec(withoutMidnight(label)) : null));
  if (new Set(days.map((day) => day?.[1])).size < 2 || days.some((day) => !day)) {return labels.map(compactCategoryLabel);}
  const monthly = days.every((day) => day?.[3] === '01');
  return days.map((day, index) => {
    const month = compactCategoryLabel(`${day?.[1]}-${day?.[2]}`);
    return monthly || !month ? month ?? labels[index] : `${Number(day?.[3])} ${String(month)}`;
  });
}

export function compactCategoryLabel(value: Scalar): Scalar {
  if (typeof value !== 'string') {return value;}
  const label = withoutMidnight(value);
  const quarter = label.match(/^(\d{4})-Q([1-4])$/);
  if (quarter) {return `Q${quarter[2]} '${quarter[1].slice(-2)}`;}
  const fullDate = label.match(/^(\d{4})-(\d{2})-(\d{2})$/);
  if (fullDate) {
    const month = monthLabels()[Number(fullDate[2]) - 1];
    const day = Number(fullDate[3]);
    return month ? `${day} ${month}` : label;
  }
  const yearMonth = label.match(/^(\d{4})-(\d{2})$/);
  if (yearMonth) {
    const month = monthLabels()[Number(yearMonth[2]) - 1];
    return month ? `${month} '${yearMonth[1].slice(-2)}` : label;
  }
  return label;
}

const BAR_COLORS = ['#4e79a7', '#f28e2b', '#e15759', '#76b7b2', '#59a14f', '#edc949'];

export function seriesColor(index: number): string {
  return index === 0 ? ACCENT_COLOR : BAR_COLORS[index % BAR_COLORS.length];
}

export function numericOf(value: Scalar): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : 0;
}

export function maxOf(values: readonly number[], floor = Number.NEGATIVE_INFINITY): number {
  return values.reduce((max, value) => Math.max(max, value), floor);
}

export function minOf(values: readonly number[], ceiling = Number.POSITIVE_INFINITY): number {
  return values.reduce((min, value) => Math.min(min, value), ceiling);
}

export function interpolateColor(ratio: number, from: string, to: string): string {
  const clamp = Math.min(1, Math.max(0, Number.isFinite(ratio) ? ratio : 0));
  const parse = (hex: string) => {
    const v = hex.replaceAll('#', '');
    return [Number.parseInt(v.slice(0, 2), 16), Number.parseInt(v.slice(2, 4), 16), Number.parseInt(v.slice(4, 6), 16)];
  };
  const [r1, g1, b1] = parse(from);
  const [r2, g2, b2] = parse(to);
  const mix = (a: number, b: number) => Math.round(a + (b - a) * clamp);
  return `rgb(${mix(r1, r2)}, ${mix(g1, g2)}, ${mix(b1, b2)})`;
}
