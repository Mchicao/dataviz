import React from 'react';
import type { VisualProps } from './types';
import { formatScalar, roleFormat } from './data';
import {
  ACCENT_COLOR, AXIS_TEXT, ChartFrame, EmptyVisual, chartSummary, dateOrder, formatAxis, maxOf, minOf, roleColumn, tr, useVisualMeta,
} from './chartPrimitives';
import {
  CategoryTicks, PlotAxes, familyRole, isField, isNumber, labelGutter, markSelection, measureRole, planCategories, rangeScale, textOf,
} from './markPrimitives';

interface BoxStats {
  label: string;
  median: number;
  highFence: number;
  lowFence: number;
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
    median,
    highFence,
    lowFence,
    q1,
    q3,
    whiskerHigh: inliers.length > 0 ? inliers.at(-1) ?? 0 : q3,
    whiskerLow: inliers.length > 0 ? inliers[0] ?? 0 : q1,
  };
}

const MAX_POINTS = 1500;

export const BoxPlotVisual: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale, width, height } = frame;

  const categoryRole = familyRole(visual, ['category', 'x_axis', 'row'], isField);
  const detailRole = familyRole(visual, ['detail', 'series', 'color'], isField);
  const valueRole = measureRole(visual, ['value', 'y_axis', 'y']);
  const labels = roleColumn(categoryRole);
  const values = roleColumn(valueRole);
  const groups = new Map<string, { row: number; value: number }[]>();
  for (const [row, value] of values.entries()) {
    if (!isNumber(value)) {continue;}
    const label = categoryRole ? textOf(labels[row]) : '';
    const group = groups.get(label);
    if (group) {group.push({ row, value });} else {groups.set(label, [{ row, value }]);}
  }
  const unordered = [...groups].flatMap(([label, points]) => {
    const box = boxStats(label, points.map((point) => point.value));
    return box ? [{ ...box, points }] : [];
  });
  if (unordered.length === 0) {
    return <EmptyVisual className="dv-boxplot" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }

  const boxes = dateOrder(unordered.map((box) => labels[box.points[0].row] ?? null)).map((index) => unordered[index]);
  const valueRef = valueRole?.ref ?? '';
  const format = roleFormat(visual, valueRef);
  const numbers = values.filter(isNumber);
  const [low, high] = [minOf(numbers), maxOf(numbers)];
  const fontSize = Math.max(7, 10 * typeScale);
  const right = 14;
  const top = 14;
  const scale = rangeScale(low, high, Math.max(2, Math.min(6, Math.floor((height - 60) / 30))));
  const left = Math.min(Math.max(40, labelGutter(scale.ticks.map((tick) => formatAxis(tick, valueRef, format)), fontSize)), width * 0.3);
  const band = (width - left - right) / boxes.length;
  const axis = planCategories(boxes.map((box) => box.label), width - left - right, height, fontSize);
  const baseline = height - (categoryRole ? axis.height : 10);
  const yAt = (value: number) => baseline - ((value - scale.min) / (scale.max - scale.min)) * (baseline - top);
  const boxWidth = Math.max(4, Math.min(64, band * 0.5));
  const showPoints = numbers.length <= MAX_POINTS;
  const selection = markSelection(props);
  const write = (value: number) => formatScalar(value, valueRef, format);

  return (
    <ChartFrame
      className="dv-boxplot"
      desc={chartSummary(tr('diagrama de caja', 'box plot'), valueRef, boxes.length, `${write(low)} – ${write(high)}`)}
      height={height}
      ref={frame.ref}
      sectionProps={{ 'data-boxplot-groups': boxes.length }}
      sid={sid}
      title={title}
      typeScale={typeScale}
      width={width}
    >
      <PlotAxes bottom={baseline} fontSize={fontSize} left={left} right={width - right} top={top}
        y={{ at: yAt, format: (tick) => formatAxis(tick, valueRef, format), ticks: scale.ticks }} />
      {boxes.map((box, index) => {
        const cx = left + (index + 0.5) * band;
        const label = box.label || 'Total';
        const cap = boxWidth * 0.22;
        const isOutlier = (value: number) => value < box.lowFence || value > box.highFence;
        const outliers = box.points.filter((point) => isOutlier(point.value));
        const { row } = box.points[0];
        return (
          <g data-boxplot-group={label} key={label}>
            <path d={`M${cx},${yAt(box.whiskerLow)}V${yAt(box.q1)}M${cx},${yAt(box.q3)}V${yAt(box.whiskerHigh)}M${cx - cap},${yAt(box.whiskerLow)}h${cap * 2}M${cx - cap},${yAt(box.whiskerHigh)}h${cap * 2}`} fill="none" stroke={AXIS_TEXT} strokeWidth="1.2" />
            <rect
              className="dv-boxplot-box"
              fill={ACCENT_COLOR}
              fillOpacity={selection.muted(row) ? 0.15 : 0.45}
              height={Math.max(2, yAt(box.q1) - yAt(box.q3))}
              stroke={ACCENT_COLOR}
              width={boxWidth}
              x={cx - boxWidth / 2}
              y={yAt(box.q3)}
              {...selection.attrs(categoryRole, row, label)}
            >
              <title>{`${label}: ${tr('mediana', 'median')} ${write(box.median)}, IQR ${write(box.q1)}–${write(box.q3)}, ${tr('bigotes', 'whiskers')} ${write(box.whiskerLow)}–${write(box.whiskerHigh)}, ${tr('atípicos', 'outliers')} ${outliers.length}`}</title>
            </rect>
            <line data-boxplot-median={label} pointerEvents="none" stroke="var(--dv-text, #172536)" strokeWidth="2" x1={cx - boxWidth / 2} x2={cx + boxWidth / 2} y1={yAt(box.median)} y2={yAt(box.median)} />
            {(showPoints ? box.points : outliers).map((point) => {
              const outlier = isOutlier(point.value);
              const name = detailRole ? textOf(roleColumn(detailRole)[point.row]) : label;
              return (
                <circle className={outlier ? 'dv-boxplot-outlier' : 'dv-boxplot-point'} cx={cx} cy={yAt(point.value)} fill={outlier ? 'none' : AXIS_TEXT} fillOpacity={selection.muted(point.row) ? 0.1 : 0.35}
                  key={point.row} r={outlier ? 2.5 : 1.8} stroke={outlier ? '#e15759' : undefined} strokeWidth={outlier ? 1.2 : undefined} {...selection.attrs(detailRole ?? categoryRole, point.row, name)}>
                  <title>{`${name}: ${outlier ? `${tr('atípico', 'outlier')} ` : ''}${write(point.value)}`}</title>
                </circle>
              );
            })}
          </g>
        );
      })}
      {categoryRole && <CategoryTicks categories={axis} fontSize={fontSize} xAt={(index) => left + (index + 0.5) * band} y={baseline} />}
    </ChartFrame>
  );
};
