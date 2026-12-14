import React from 'react';
import type { VisualProps } from './types';
import { formatScalar, getRole } from './data';
import { truncateLabel } from './axisDensity';
import {
  ACCENT_COLOR,
  AXIS_TEXT,
  ChartFrame,
  EmptyVisual,
  GRID_COLOR,
  formatAxis,
  roleColumn,
  useVisualMeta,
} from './chartPrimitives';

interface BoxStats {
  label: string;
  max: number;
  median: number;
  min: number;
  outliers: number[];
  q1: number;
  q3: number;
  whiskerHigh: number;
  whiskerLow: number;
}

function quantile(sorted: number[], q: number): number {
  if (sorted.length === 0) {return 0;}
  const pos = (sorted.length - 1) * q;
  const base = Math.floor(pos);
  const bVal = sorted[base] ?? 0;
  const next = sorted[base + 1];
  return next === undefined ? bVal : bVal + (pos - base) * (next - bVal);
}

function boxStats(label: string, values: number[]): BoxStats | null {
  const sorted = [...values].sort((a, b) => a - b);
  if (sorted.length === 0) {return null;}
  const q1 = quantile(sorted, 0.25);
  const median = quantile(sorted, 0.5);
  const q3 = quantile(sorted, 0.75);
  const iqr = q3 - q1;
  const lowFence = q1 - 1.5 * iqr;
  const highFence = q3 + 1.5 * iqr;
  const inliers = sorted.filter((v) => v >= lowFence && v <= highFence);
  return {
    label,
    max: sorted.at(-1) ?? 0,
    median,
    min: sorted[0] ?? 0,
    outliers: sorted.filter((v) => v < lowFence || v > highFence),
    q1,
    q3,
    whiskerHigh: inliers.length > 0 ? inliers.at(-1) ?? 0 : q3,
    whiskerLow: inliers.length > 0 ? inliers[0] ?? 0 : q1,
  };
}

export const BoxPlotVisual: React.FC<VisualProps> = ({ visual }) => {
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale } = frame;

  const categoryRole = getRole(visual, ['category', 'x_axis', 'detail']);
  const valueRole = getRole(visual, ['value', 'y_axis', 'y']);
  const labels = roleColumn(categoryRole);
  const values = roleColumn(valueRole).map((cell) => (typeof cell === 'number' && Number.isFinite(cell) ? cell : null));

  const groups = new Map<string, number[]>();
  const single: number[] = [];
  for (let i = 0; i < values.length; i += 1) {
    const value = values[i];
    if (value === null) {continue;}
    const label = labels.length > 0 ? String(labels[i] ?? '') : '';
    if (label) {
      const group = groups.get(label) ?? [];
      group.push(value);
      groups.set(label, group);
    } else {
      single.push(value);
    }
  }
  const boxes = (labels.length > 0
    ? [...groups.entries()].map(([label, groupValues]) => boxStats(label, groupValues))
    : [boxStats('', single)]).filter((box): box is BoxStats => box !== null);

  if (boxes.length === 0) {
    return <EmptyVisual className="dv-boxplot" reason="no data" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }

  const format = visual.format_string;
  const valueRef = valueRole?.ref ?? '';
  const allValues = boxes.flatMap((box) => [...box.outliers, box.whiskerLow, box.whiskerHigh]);
  const yMin = Math.min(...allValues);
  const yMax = Math.max(...allValues);
  const span = Math.max(yMax - yMin, 1);
  const maxTickLen = Math.max(formatAxis(yMax, valueRef, format).length, formatAxis(yMin, valueRef, format).length);
  const left = Math.min(Math.max(48, maxTickLen * 6.2 + 16), frame.width * 0.3);
  const right = 14;
  const top = 16;
  const bottom = 34;
  const innerWidth = frame.width - left - right;
  const innerHeight = frame.height - top - bottom;
  const baseline = frame.height - bottom;
  const yAt = (value: number) => top + ((yMax - value) / span) * innerHeight;
  const bandWidth = innerWidth / boxes.length;
  const boxWidth = Math.max(8, Math.min(64, bandWidth * 0.5));
  const tickCount = Math.max(2, Math.min(6, Math.floor(innerHeight / 26)));
  const ticks = Array.from({ length: tickCount }, (_, i) => yMin + (span * i) / (tickCount - 1));
  const fontSz = Math.max(7, 10 * typeScale);

  return (
    <ChartFrame
      className="dv-boxplot"
      desc={`box plot of ${valueRef} across ${boxes.length} group(s), overall range ${formatScalar(yMin, valueRef, format)} to ${formatScalar(yMax, valueRef, format)}; whiskers at 1.5x IQR.`}
      height={frame.height}
      ref={frame.ref}
      sectionProps={{ 'data-boxplot-groups': boxes.length }}
      sid={sid}
      title={title}
      typeScale={typeScale}
      width={frame.width}
    >
      {ticks.map((tick) => {
        const y = yAt(tick);
        return (
          <g key={tick}>
            <line x1={left} y1={y} x2={frame.width - right} y2={y} stroke={GRID_COLOR} strokeDasharray="3 3" />
            <text x={left - 6} y={y + 3.5} textAnchor="end" fill={AXIS_TEXT} fontSize={fontSz}>
              {formatAxis(tick, valueRef, format)}
            </text>
          </g>
        );
      })}
      {boxes.map((box, i) => {
        const cx = left + i * bandWidth + bandWidth / 2;
        const label = box.label || 'Total';
        const cap = boxWidth * 0.22;
        return (
          <g data-boxplot-group={label} key={label}>
            <line stroke={AXIS_TEXT} strokeWidth="1.2" x1={cx} x2={cx} y1={yAt(box.whiskerLow)} y2={yAt(box.q1)} />
            <line stroke={AXIS_TEXT} strokeWidth="1.2" x1={cx} x2={cx} y1={yAt(box.q3)} y2={yAt(box.whiskerHigh)} />
            <line stroke={AXIS_TEXT} strokeWidth="1.2" x1={cx - cap} x2={cx + cap} y1={yAt(box.whiskerLow)} y2={yAt(box.whiskerLow)} />
            <line stroke={AXIS_TEXT} strokeWidth="1.2" x1={cx - cap} x2={cx + cap} y1={yAt(box.whiskerHigh)} y2={yAt(box.whiskerHigh)} />
            <rect
              className="dv-boxplot-box"
              fill={ACCENT_COLOR}
              fillOpacity="0.55"
              height={Math.max(2, Math.abs(yAt(box.q1) - yAt(box.q3)))}
              rx="2"
              width={boxWidth}
              x={cx - boxWidth / 2}
              y={Math.min(yAt(box.q1), yAt(box.q3))}
            >
              <title>{`${label}: mediana ${formatScalar(box.median, valueRef, format)}, IQR ${formatScalar(box.q1, valueRef, format)}–${formatScalar(box.q3, valueRef, format)}, bigotes ${formatScalar(box.whiskerLow, valueRef, format)}–${formatScalar(box.whiskerHigh, valueRef, format)}, outliers ${box.outliers.length}`}</title>
            </rect>
            <line data-boxplot-median={label} stroke="#172536" strokeWidth="2" x1={cx - boxWidth / 2} x2={cx + boxWidth / 2} y1={yAt(box.median)} y2={yAt(box.median)} />
            {box.outliers.map((outlier, oi) => (
              <circle className="dv-boxplot-outlier" cx={cx} cy={yAt(outlier)} fill="none" key={oi} r="2.5" stroke="#e15759" strokeWidth="1.2">
                <title>{`${label}: outlier ${formatScalar(outlier, valueRef, format)}`}</title>
              </circle>
            ))}
            <text textAnchor="middle" x={cx} y={baseline + 14} fill={AXIS_TEXT} fontSize={fontSz}>
              <title>{label}</title>
              {truncateLabel(label, 12)}
            </text>
          </g>
        );
      })}
      <line x1={left} y1={baseline} x2={frame.width - right} y2={baseline} stroke="var(--dv-axis-line, #b9c2cb)" />
    </ChartFrame>
  );
};

