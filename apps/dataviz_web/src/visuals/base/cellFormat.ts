import type { CellFormat, Scalar } from '../../runtime/types';
import { interpolateColor } from './chartPrimitives';
import { inkOn } from './measureColor';
import { isOpaqueHex } from './surfaceContrast';

export const EXACT_NUMBER = /^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$/;

export function cellFormat(format: CellFormat | undefined, values: readonly (Scalar | undefined)[]): (value: Scalar | undefined) => React.CSSProperties | null {
  const { bars, scale } = format ?? {};
  const fill = scale && isOpaqueHex(scale.min) && isOpaqueHex(scale.max) ? scale : undefined;
  const bar = bars && isOpaqueHex(bars.positive) && (bars.negative === undefined || isOpaqueHex(bars.negative)) ? bars : undefined;
  if (!fill && !bar) {return () => null;}
  const number = (value: Scalar | undefined) => {
    if (value === null && fill?.null_as_zero) {return 0;}
    if (typeof value === 'string' && EXACT_NUMBER.test(value)) {return Number(value);}
    return typeof value === 'number' ? value : NaN;
  };
  let min = Infinity;
  let max = -Infinity;
  for (const value of values) {
    const n = number(value);
    if (Number.isFinite(n)) {
      min = Math.min(min, n);
      max = Math.max(max, n);
    }
  }
  const start = Math.min(0, min);
  const span = Math.max(0, max) - start;
  if (min > max || !Number.isFinite(span)) {return () => null;}
  const position = (n: number) => `${(n - start) / span * 100}%`;
  return (value) => {
    const n = number(value);
    if (!Number.isFinite(n)) {return null;}
    const style: React.CSSProperties = {};
    if (fill) {
      style.backgroundColor = interpolateColor(max === min ? 0.5 : (n - min) / (max - min), fill.min, fill.max);
      style.color = inkOn(style.backgroundColor);
    }
    if (bar && n !== 0 && span) {
      const color = n < 0 ? bar.negative ?? bar.positive : bar.positive;
      const left = position(Math.min(0, n));
      const right = position(Math.max(0, n));
      style.backgroundImage = `linear-gradient(to ${bar.reverse ? 'left' : 'right'}, transparent ${left}, ${color} ${left}, ${color} ${right}, transparent ${right})`;
      style.backgroundSize = '100% 4px';
      style.backgroundPosition = 'bottom';
      style.backgroundRepeat = 'no-repeat';
    } else if (!fill) {return null;}
    return style;
  };
}
