import type { CellFormat, CellIconBound, CellIcons, Scalar } from '../../runtime/types';
import { interpolateColor } from './chartPrimitives';
import { inkOn } from './measureColor';
import { isOpaqueHex } from './surfaceContrast';

export const EXACT_NUMBER = /^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$/;

export interface CellIconMatch {
  readonly icon: string;
  readonly layout: CellIcons['layout'];
}

function numericOf(value: Scalar | undefined, nullAsZero = false): number {
  if (value === null && nullAsZero) {return 0;}
  if (typeof value === 'string' && EXACT_NUMBER.test(value)) {return Number(value);}
  return typeof value === 'number' ? value : NaN;
}

function extentOf(values: readonly (Scalar | undefined)[], nullAsZero = false): readonly [number, number] | null {
  let min = Infinity;
  let max = -Infinity;
  for (const value of values) {
    const n = numericOf(value, nullAsZero);
    if (Number.isFinite(n)) {
      min = Math.min(min, n);
      max = Math.max(max, n);
    }
  }
  return min <= max ? [min, max] : null;
}

export function cellFormat(format: CellFormat | undefined, values: readonly (Scalar | undefined)[]): (value: Scalar | undefined, baseFill?: string) => React.CSSProperties | null {
  const { bars, scale } = format ?? {};
  const fill = scale && isOpaqueHex(scale.min) && isOpaqueHex(scale.max) ? scale : undefined;
  const bar = bars && isOpaqueHex(bars.positive) && (bars.negative === undefined || isOpaqueHex(bars.negative)) ? bars : undefined;
  if (!fill && !bar) {return () => null;}
  const nullAsZero = Boolean(fill?.null_as_zero);
  const extent = extentOf(values, nullAsZero);
  if (!extent) {return () => null;}
  const [min, max] = extent;
  const start = Math.min(0, min);
  const span = Math.max(0, max) - start;
  if (!Number.isFinite(span)) {return () => null;}
  const position = (n: number) => `${(n - start) / span * 100}%`;
  return (value, baseFill) => {
    const n = numericOf(value, nullAsZero);
    if (!Number.isFinite(n)) {return null;}
    const style: React.CSSProperties = {};
    if (fill) {
      style.backgroundColor = interpolateColor(max === min ? 0.5 : (n - min) / (max - min), fill.min, fill.max);
      style.color = inkOn(style.backgroundColor);
    }
    if (bar && n !== 0 && span) {
      const color = n < 0 ? bar.negative ?? bar.positive : bar.positive;
      const dir = bar.reverse ? 'left' : 'right';
      const left = position(Math.min(0, n));
      const right = position(Math.max(0, n));
      const barLayer = `linear-gradient(to ${dir}, transparent ${left}, ${color} ${left}, ${color} ${right}, transparent ${right})`;
      const ink = style.color ?? (baseFill ? inkOn(baseFill) : '#172536');
      const veil = inkOn(color) === ink ? undefined : ink === '#ffffff' ? 'rgb(23 37 54 / 62%)' : 'rgb(255 255 255 / 65%)';
      style.backgroundImage = veil
        ? `linear-gradient(to ${dir}, transparent ${left}, ${veil} ${left}, ${veil} ${right}, transparent ${right}), ${barLayer}`
        : barLayer;
      style.backgroundSize = 'calc(100% - 4px) calc(100% - 4px)';
      style.backgroundPosition = 'center';
      style.backgroundRepeat = 'no-repeat';
    } else if (!fill) {return null;}
    return style;
  };
}

function thresholdOf(bound: CellIconBound, min: number, max: number): number {
  return bound.percent === undefined ? bound.value : min + bound.percent * (max - min);
}

export function cellIcon(format: CellFormat | undefined, values: readonly (Scalar | undefined)[]): (value: Scalar | undefined) => CellIconMatch | null {
  const icons = format?.icons;
  if (!icons || !icons.rules.length || !['before', 'after', 'only'].includes(icons.layout)) {return () => null;}
  const extent = extentOf(values);
  if (!extent) {return () => null;}
  const [min, max] = extent;
  const rules = icons.rules.flatMap((rule) => {
    const gt = rule.gt ? thresholdOf(rule.gt, min, max) : undefined;
    const gte = rule.gte ? thresholdOf(rule.gte, min, max) : undefined;
    const lt = rule.lt ? thresholdOf(rule.lt, min, max) : undefined;
    const lte = rule.lte ? thresholdOf(rule.lte, min, max) : undefined;
    const bounds = [gt, gte, lt, lte].filter((bound) => bound !== undefined);
    return bounds.length > 0 && bounds.every(Number.isFinite) ? [{ gt, gte, icon: rule.icon, lt, lte }] : [];
  });
  if (!rules.length) {return () => null;}
  return (value) => {
    const n = numericOf(value);
    if (!Number.isFinite(n)) {return null;}
    for (const rule of rules) {
      if ((rule.gt === undefined || n > rule.gt)
        && (rule.gte === undefined || n >= rule.gte)
        && (rule.lt === undefined || n < rule.lt)
        && (rule.lte === undefined || n <= rule.lte)) {
        return { icon: rule.icon, layout: icons.layout };
      }
    }
    return null;
  };
}
