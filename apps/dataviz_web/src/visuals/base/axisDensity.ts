import type { Scalar } from '../../runtime/types';


type LabelMode = 'horizontal' | 'rotated' | 'truncated';

export interface AxisDensityPlan {
  readonly stride: number;
  readonly mode: LabelMode;
  readonly maxChars: number;
}

const CHARS_PER_PIXEL = 1 / 6.2;
const ROTATED_MIN_PX_PER_TICK = 14;
const MIN_TRUNCATED_CHARS = 4;
const LONGEST_KEPT_LABEL = 11;

function maxLabelLength(labels: Scalar[]): number {
  let longest = 0;
  for (const label of labels) {
    const len = String(label ?? '').length;
    if (len > longest) {longest = len;}
  }
  return longest;
}

export function planAxisDensity(
  labels: Scalar[],
  availableWidth: number,
  rotatedSpace = 60,
): AxisDensityPlan {
  const count = Math.max(labels.length, 1);
  const pxPerTick = availableWidth / count;

  if (pxPerTick < ROTATED_MIN_PX_PER_TICK) {
    const labelWidth = Math.min(LONGEST_KEPT_LABEL, Math.max(MIN_TRUNCATED_CHARS, maxLabelLength(labels))) / CHARS_PER_PIXEL + 6;
    const maxTicks = Math.max(2, Math.floor(availableWidth / labelWidth));
    const stride = Math.ceil(count / maxTicks);
    const shown = Math.ceil(count / stride);
    const chars = Math.max(MIN_TRUNCATED_CHARS, Math.floor(shown > 1 ? (availableWidth / shown - 6) * CHARS_PER_PIXEL : 24));
    return { maxChars: chars, mode: 'truncated', stride };
  }

  const longest = maxLabelLength(labels);
  const fitsHorizontal = longest * 6.5 <= pxPerTick - 4;
  const canRotate = rotatedSpace >= ROTATED_MIN_PX_PER_TICK;
  if (fitsHorizontal || !canRotate) {
    return { maxChars: 0, mode: 'horizontal', stride: 1 };
  }
  const maxChars = Math.max(2, Math.floor((rotatedSpace - 6) / 3.6));
  return { maxChars, mode: 'rotated', stride: Math.ceil(24 / pxPerTick) };
}

export function truncateLabel(label: Scalar, maxChars: number): string {
  const text = String(label ?? '');
  if (maxChars <= 0 || text.length <= maxChars) {return text;}
  if (maxChars <= 1) {return text.slice(0, Math.max(maxChars, 1));}
  return `${text.slice(0, maxChars - 1).trimEnd()}…`;
}
