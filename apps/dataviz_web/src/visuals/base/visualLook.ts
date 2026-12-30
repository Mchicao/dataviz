import type { AxisLook, AxisRangeLook, InterpretedRole, InterpretedVisual, Scalar, VisualLook } from '../../runtime/types';
import { seriesColor } from './chartPrimitives';
import { isOpaqueHex } from './surfaceContrast';

export type Paint = (index: number, series?: Scalar, category?: Scalar) => string;

export function axisRangeFor(visual: InterpretedVisual, role: InterpretedRole | undefined): AxisRangeLook | undefined {
  const ranges = visual.look?.axis_ranges;
  if (!ranges || !role) {return undefined;}
  const name = Object.entries(visual.roles).find(([, entry]) => entry === role || entry.ref === role.ref)?.[0];
  return name ? ranges[name] : undefined;
}

export const hasFixedRange = (range?: AxisRangeLook) => Number.isFinite(range?.start) || Number.isFinite(range?.end);

export const withinAxis = (value: number, range?: AxisRangeLook) => value >= (range?.start ?? -Infinity) && value <= (range?.end ?? Infinity);

function named(colors: Readonly<Record<string, string>> | undefined, member: Scalar | undefined): string | undefined {
  const name = String(member);
  const color = colors && Object.hasOwn(colors, name) ? colors[name] : undefined;
  return isOpaqueHex(color) ? color : undefined;
}

export function memberColor(look: VisualLook | undefined, series?: Scalar, category?: Scalar): string | undefined {
  return named(look?.series_colors, series) ?? named(look?.category_colors, series) ?? named(look?.category_colors, category);
}

export const axisTitle = (axis: AxisLook | undefined): string | undefined => (
  axis?.show === false || axis?.show_title === false ? undefined : axis?.title
);

export const mirrored = (at: (value: number) => number, sum: number, isReversed: boolean | undefined): ((value: number) => number) => (
  isReversed ? (value) => sum - at(value) : at
);

export const stepped = (points: readonly (readonly [number, number])[], shape: string | undefined): string[] => points.flatMap(([x, y], index) => {
  const [lastX, lastY] = points[index - 1] ?? [x, y];
  const turn = shape === 'step_after' ? x : shape === 'step_before' ? lastX : (lastX + x) / 2;
  return shape && index > 0 ? [`${turn},${lastY}`, `${turn},${y}`, `${x},${y}`] : [`${x},${y}`];
});

export function paintOf(look: VisualLook | undefined, base: (index: number) => string = seriesColor): Paint {
  const palette = look?.color_palette ?? [];
  return (index, series, category) => {
    const listed = index > 0 ? palette[index % palette.length] : undefined;
    return memberColor(look, series, category) ?? (isOpaqueHex(listed) ? listed : base(index));
  };
}
