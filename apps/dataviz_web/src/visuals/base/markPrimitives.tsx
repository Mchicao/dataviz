import type { InterpretedRole, InterpretedVisual, Scalar } from '../../runtime/types';
import type { VisualProps } from './types';
import { planAxisDensity, truncateLabel } from './axisDensity';
import type { AxisDensityPlan } from './axisDensity';
import { AXIS_TEXT, GRID_COLOR, compactCategoryLabels, maxOf, niceStep, roleColumn, selectAttrs, seriesColor, tr, withoutMidnight } from './chartPrimitives';
import { measureColor } from './measureColor';
import type { MeasureColor } from './measureColor';
import { planLegend } from './seriesLegend';
import type { LegendPlan } from './seriesLegend';

export const MUTED_OPACITY = 0.3;

const suffixOf = (name: string): number => Number(/_(\d+)$/.exec(name)?.[1] ?? 0);

export const isMeasure = (role: InterpretedRole): boolean => role.ref.startsWith('measure:');
export const isField = (role: InterpretedRole): boolean => !isMeasure(role);
export const isNumber = (value: Scalar | undefined): value is number => typeof value === 'number' && Number.isFinite(value);
export const isBlank = (value: Scalar | undefined): value is null | undefined | '' => value === null || value === undefined || value === '';

export function familyRoles(
  visual: InterpretedVisual,
  families: readonly string[],
  accept: (role: InterpretedRole) => boolean = () => true,
): InterpretedRole[] {
  const seen = new Set<string>();
  return families.flatMap((family) => Object.entries(visual.roles)
    .filter(([name]) => name === family || (name.startsWith(`${family}_`) && /^\d+$/.test(name.slice(family.length + 1))))
    .sort(([left], [right]) => suffixOf(left) - suffixOf(right))
    .map(([, role]) => role))
    .filter((role) => accept(role) && !seen.has(role.ref) && Boolean(seen.add(role.ref)));
}

export const familyRole = (...args: Parameters<typeof familyRoles>): InterpretedRole | undefined => familyRoles(...args)[0];

export const textOf = (value: Scalar | undefined): string => (isBlank(value) ? tr('(En blanco)', '(Blank)') : withoutMidnight(String(value)));

export interface MarkSelection {
  attrs: (role: InterpretedRole | undefined, row: number, label: string) => Record<string, unknown>;
  muted: (row: number) => boolean;
}

export function markSelection({ visual, onDataSelect, selectedFieldRef, selectedValue }: VisualProps): MarkSelection {
  const marked = selectedFieldRef && selectedValue !== undefined
    ? roleColumn(Object.values(visual.roles).find((role) => role.ref === selectedFieldRef)) : [];
  return {
    attrs: (role, row, label) => {
      const value = roleColumn(role)[row];
      return selectAttrs(role?.ref.startsWith('field:') && onDataSelect && (typeof value === 'string' || typeof value === 'number')
        ? () => onDataSelect(visual, role.ref, value, row) : undefined, label);
    },
    muted: (row) => marked.length > 0 && String(marked[row]) !== String(selectedValue),
  };
}

export interface MarkColors {
  fillAt: (row: number) => string;
  legend: LegendPlan | null;
  legendHeight: number;
  names: string[];
  textAt: (row: number) => string;
  tint?: MeasureColor;
}

export function markColors(visual: InterpretedVisual, role: InterpretedRole | undefined, width: number, height: number, fontSize: number): MarkColors {
  const tint = measureColor(role, visual);
  const column = role && isField(role) ? roleColumn(role).map(textOf) : [];
  const names = [...new Set(column)].sort();
  const indexes = new Map(names.map((name, index) => [name, index]));
  const legend = visual.properties?.show_category_labels === false ? null : planLegend(names, width, height, fontSize);
  return {
    fillAt: (row) => tint?.fillAt(row) ?? seriesColor(indexes.get(column[row]) ?? 0),
    legend,
    legendHeight: legend?.height ?? (tint ? Math.ceil(fontSize * 1.4) + 4 : 0),
    names,
    textAt: (row) => column[row] ?? '',
    tint,
  };
}

export interface NumericScale { max: number; min: number; ticks: number[] }

export function rangeScale(low: number, high: number, count: number): NumericScale {
  const reach = high > low ? high - low : Math.abs(high) || 1;
  const step = niceStep(reach / Math.max(1, count - 1));
  const min = Math.floor((high > low ? low : low - reach / 2) / step + 1e-6) * step;
  const max = Math.ceil((high > low ? high : high + reach / 2) / step - 1e-6) * step;
  return { max, min, ticks: Array.from({ length: Math.round((max - min) / step) + 1 }, (_, index) => Number((min + index * step).toPrecision(12))) };
}

export function inkOn(fill: string): string {
  const hex = /^#([\da-f]{2})([\da-f]{2})([\da-f]{2})$/i.exec(fill);
  const channels = hex ? hex.slice(1).map((part) => Number.parseInt(part, 16)) : /^rgb\((\d+), (\d+), (\d+)\)$/.exec(fill)?.slice(1).map(Number);
  if (!channels) {return '#ffffff';}
  const [red, green, blue] = channels.map((channel) => {
    const share = channel / 255;
    return share <= 0.03928 ? share / 12.92 : ((share + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * red + 0.7152 * green + 0.0722 * blue > 0.22 ? '#172536' : '#ffffff';
}

export function PlotAxes({ bottom, fontSize, left, right, top, x, y }: {
  bottom: number;
  fontSize: number;
  left: number;
  right: number;
  top: number;
  x?: { at: (value: number) => number; format: (value: number) => string; ticks: number[] };
  y: { at: (value: number) => number; format: (value: number) => string; ticks: number[] };
}) {
  return (
    <>
      {y.ticks.map((tick) => (
        <g key={`y${tick}`}>
          <line stroke={GRID_COLOR} strokeDasharray={tick === 0 ? undefined : '3 3'} x1={left} x2={right} y1={y.at(tick)} y2={y.at(tick)} />
          <text fill={AXIS_TEXT} fontSize={fontSize} textAnchor="end" x={left - 6} y={y.at(tick) + 3.5}>{y.format(tick)}</text>
        </g>
      ))}
      {x?.ticks.map((tick) => (
        <g key={`x${tick}`}>
          <line stroke={GRID_COLOR} strokeDasharray={tick === 0 ? undefined : '3 3'} x1={x.at(tick)} x2={x.at(tick)} y1={top} y2={bottom} />
          <text fill={AXIS_TEXT} fontSize={fontSize} textAnchor="middle" x={x.at(tick)} y={bottom + fontSize + 5}>{x.format(tick)}</text>
        </g>
      ))}
      <line stroke="var(--dv-axis-line, #b9c2cb)" x1={left} x2={right} y1={bottom} y2={bottom} />
    </>
  );
}

export const measureRole = (visual: InterpretedVisual, families: readonly string[]): InterpretedRole | undefined => (
  familyRole(visual, families, isMeasure) ?? familyRole(visual, families)
);

export const labelGutter = (labels: readonly string[], fontSize: number): number => maxOf(labels.map((label) => label.length), 2) * fontSize * 0.6 + 16;

export interface CategoryPlan {
  height: number;
  labels: Scalar[];
  names: string[];
  plan: AxisDensityPlan;
}

export function planCategories(categories: readonly Scalar[], width: number, height: number, fontSize: number): CategoryPlan {
  const names = categories.map(textOf);
  const labels = compactCategoryLabels(names);
  const plan = planAxisDensity(labels, width, Math.max(0, Math.min(52, height * 0.24)));
  return { height: plan.mode === 'rotated' ? 58 : fontSize + 12, labels, names, plan };
}

export function CategoryTicks({ categories, fontSize, xAt, y }: { categories: CategoryPlan; fontSize: number; xAt: (index: number) => number; y: number }) {
  const { labels, names, plan } = categories;
  const rotated = plan.mode === 'rotated';
  const base = y + fontSize + 5;
  return labels.map((label, index) => (index % plan.stride === 0 ? (
    <text data-axis-label="true" fill={AXIS_TEXT} fontSize={fontSize} key={index} textAnchor={rotated ? 'end' : 'middle'}
      transform={rotated ? `rotate(-38 ${xAt(index)} ${base})` : undefined} x={xAt(index)} y={base}>
      <title>{names[index]}</title>
      {truncateLabel(label, plan.maxChars)}
    </text>
  ) : null));
}

export function RowTicks({ band, fontSize, names, top, x }: { band: number; fontSize: number; names: readonly string[]; top: number; x: number }) {
  const stride = Math.max(1, Math.ceil((fontSize + 2) / band));
  const maxChars = Math.max(3, Math.floor((x - 4) / (fontSize * 0.56)));
  return names.map((name, index) => (index % stride === 0 ? (
    <text fill={AXIS_TEXT} fontSize={fontSize} key={index} textAnchor="end" x={x} y={top + (index + 0.5) * band + fontSize * 0.35}>
      <title>{name}</title>
      {truncateLabel(name, maxChars)}
    </text>
  ) : null));
}
