import type { InterpretedRole, InterpretedVisual, Scalar } from '../../runtime/types';
import { AXIS_TEXT, formatAxis, formatDetail, interpolateColor, maxOf, minOf, roleColumn, roleLabel, tr } from './chartPrimitives';

const LOW = '#b85a0d';
const NEUTRAL = '#d9d9d9';
const HIGH = '#26588f';
const PALE = '#b9ddf1';
const LEGEND_STEPS = 24;

export interface MeasureColor {
  format?: string;
  fillAt: (row: number) => string | undefined;
  inkAt: (row: number) => string;
  label: string;
  max: number;
  min: number;
  ref: string;
  shade: (value: number) => string;
  valueAt: (row: number) => number | null;
}

const isNumber = (value: Scalar | undefined): value is number => typeof value === 'number' && Number.isFinite(value);

export function measureShade(min: number, max: number): { shade: (value: number) => string; strength: (value: number) => number } {
  const reach = Math.max(Math.abs(min), Math.abs(max)) || 1;
  if (min < 0) {
    return {
      shade: (value) => interpolateColor(Math.abs(value) / reach, NEUTRAL, value < 0 ? LOW : HIGH),
      strength: (value) => Math.abs(value) / reach,
    };
  }
  const span = max - min || 1;
  return { shade: (value) => interpolateColor((value - min) / span, PALE, HIGH), strength: (value) => (value - min) / span };
}

export function measureColor(role: InterpretedRole | undefined, visual: InterpretedVisual): MeasureColor | undefined {
  if (!role?.ref.startsWith('measure:')) {return undefined;}
  const column = roleColumn(role);
  const numbers = column.filter(isNumber);
  if (numbers.length === 0) {return undefined;}
  const [min, max] = [minOf(numbers), maxOf(numbers)];
  if (min === max) {return undefined;}
  const { shade, strength } = measureShade(min, max);
  const valueAt = (row: number) => {
    const value = column[row];
    return isNumber(value) ? value : null;
  };
  return {
    fillAt: (row) => {
      const value = valueAt(row);
      return value === null ? undefined : shade(value);
    },
    format: visual.role_formats?.[role.ref],
    inkAt: (row) => (strength(valueAt(row) ?? min) > 0.55 ? '#ffffff' : AXIS_TEXT),
    label: roleLabel(visual, role.ref),
    max,
    min,
    ref: role.ref,
    shade,
    valueAt,
  };
}

export const measureColorText = (color: MeasureColor | undefined, row: number): string => {
  const value = color?.valueAt(row) ?? null;
  return color && value !== null ? `; ${color.label}: ${formatDetail(value, color.ref, color.format)}` : '';
};

export function MeasureColorLegend({ color, fontSize, left, y }: { color: MeasureColor; fontSize: number; left: number; y: number }) {
  const name = color.label;
  const low = formatAxis(color.min, color.ref, color.format);
  const start = left + (name.length + low.length + 1) * fontSize * 0.58 + 8;
  const step = 3;
  return (
    <g aria-label={`${tr('Escala de color', 'Color scale')}: ${name}`} data-measure-color="true" fontSize={fontSize}>
      <text fill={AXIS_TEXT} x={left} y={y}>{`${name} ${low}`}</text>
      {Array.from({ length: LEGEND_STEPS }, (_, index) => (
        <rect
          fill={color.shade(color.min + ((color.max - color.min) * index) / (LEGEND_STEPS - 1))}
          height="8"
          key={index}
          width={step + 0.5}
          x={start + index * step}
          y={y - 8}
        />
      ))}
      <text fill={AXIS_TEXT} x={start + LEGEND_STEPS * step + 6} y={y}>{formatAxis(color.max, color.ref, color.format)}</text>
    </g>
  );
}
