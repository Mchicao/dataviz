import type { InterpretedRole, InterpretedVisual, Scalar, VisualLook } from '../../runtime/types';
import { AXIS_TEXT, formatAxis, formatDetail, interpolateColor, maxOf, minOf, roleColumn, roleLabel, tr } from './chartPrimitives';
import { memberColor } from './visualLook';
import { isOpaqueHex } from './surfaceContrast';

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
  members?: readonly (readonly [string, string])[];
  min: number;
  ref: string;
  shade: (value: number) => string;
  valueAt: (row: number) => number | null;
}

const isNumber = (value: Scalar | undefined): value is number => typeof value === 'number' && Number.isFinite(value);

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

interface Shading {
  ink: (value: number) => string;
  shade: (value: number) => string;
}

function scaleShade(min: number, max: number, scale: NonNullable<VisualLook['color_scale']>): Shading {
  const { max_color: high, mid_color: middle, min_color: low } = scale;
  const reach = Math.max(Math.abs(min), Math.abs(max)) || 1;
  const shareOf = (value: number) => (middle && !scale.input && min < 0 && max > 0 ? 0.5 + value / (2 * reach) : (value - min) / (max - min || 1));
  const shade = (value: number) => {
    const share = shareOf(value);
    if (!isOpaqueHex(middle)) {return interpolateColor(share, low, high);}
    return share < 0.5 ? interpolateColor(share * 2, low, middle) : interpolateColor(share * 2 - 1, middle, high);
  };
  return { ink: (value) => inkOn(shade(value)), shade };
}

export function measureShade(min: number, max: number, scale?: VisualLook['color_scale']): Shading {
  if (isOpaqueHex(scale?.min_color) && isOpaqueHex(scale?.max_color)) {return scaleShade(min, max, scale!);}
  const inkFor = (strength: number) => (strength > 0.55 ? '#ffffff' : AXIS_TEXT);
  const reach = Math.max(Math.abs(min), Math.abs(max)) || 1;
  if (min < 0) {
    return {
      ink: (value) => inkFor(Math.abs(value) / reach),
      shade: (value) => interpolateColor(Math.abs(value) / reach, NEUTRAL, value < 0 ? LOW : HIGH),
    };
  }
  const span = max - min || 1;
  return { ink: (value) => inkFor((value - min) / span), shade: (value) => interpolateColor((value - min) / span, PALE, HIGH) };
}

function memberTint(role: InterpretedRole, visual: InterpretedVisual, column: Scalar[]): MeasureColor | undefined {
  const members = [...new Set(column.map(String))].sort().flatMap((name) => {
    const color = memberColor(visual.look, name);
    return color ? [[name, color] as const] : [];
  });
  if (members.length === 0) {return undefined;}
  const fillAt = (row: number) => memberColor(visual.look, column[row]);
  return {
    fillAt,
    inkAt: (row) => inkOn(fillAt(row) ?? ''),
    label: roleLabel(visual, role.ref),
    max: 0,
    members,
    min: 0,
    ref: role.ref,
    shade: () => NEUTRAL,
    valueAt: () => null,
  };
}

export const FORMAT_COLOR_REF = 'measure:__format_color';

export function pointColorRole(visual: InterpretedVisual): InterpretedRole | undefined {
  const scale = visual.look?.color_scale;
  if (!scale?.input) {return undefined;}
  const ref = scale.supplemental ? FORMAT_COLOR_REF : scale.input;
  if ((visual.roles.color?.ref ?? ref) !== ref) {return undefined;}
  return Object.values(visual.roles).find((role) => role.ref === ref);
}

export function pointFill(visual: InterpretedVisual): ((row: number) => string | undefined) | undefined {
  const role = pointColorRole(visual);
  const scale = visual.look?.color_scale;
  if (!role || !isOpaqueHex(scale?.min_color) || !isOpaqueHex(scale?.max_color)) {return undefined;}
  const column = roleColumn(role).map((value) => value === null && scale?.null_as_zero ? 0 : value);
  const values = column.filter(isNumber);
  if (!values.length) {return undefined;}
  const { shade } = measureShade(minOf(values), maxOf(values), scale);
  const fills = column.map((value) => (isNumber(value) ? shade(value) : null));
  return (row: number) => fills[row] ?? undefined;
}

export function measureColor(role: InterpretedRole | undefined, visual: InterpretedVisual): MeasureColor | undefined {
  if (!role?.ref.startsWith('measure:')) {return undefined;}
  const column = roleColumn(role);
  const numbers = column.filter(isNumber);
  if (numbers.length === 0) {return memberTint(role, visual, column);}
  const [min, max] = [minOf(numbers), maxOf(numbers)];
  if (min === max) {return undefined;}
  const { ink, shade } = measureShade(min, max, visual.look?.color_scale);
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
    inkAt: (row) => ink(valueAt(row) ?? min),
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
  if (color.members) {
    const slot = maxOf(color.members.map(([member]) => member.length)) * fontSize * 0.6 + 22;
    return (
      <g aria-label={`${tr('Escala de color', 'Color scale')}: ${name}`} data-member-color="true" fontSize={fontSize}>
        {color.members.map(([member, fill], index) => (
          <g key={member}>
            <rect fill={fill} height="8" rx="2" width="8" x={left + index * slot} y={y - 8} />
            <text fill={AXIS_TEXT} x={left + index * slot + 12} y={y}>{member}</text>
          </g>
        ))}
      </g>
    );
  }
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
