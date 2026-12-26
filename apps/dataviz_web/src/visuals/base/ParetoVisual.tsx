import React from 'react';
import type { InterpretedVisual } from '../../runtime/types';
import type { VisualProps } from './types';
import { withRowTotals } from './RowTotals';
import { formatScalar, roleFormat } from './data';
import {
  ACCENT_COLOR, AXIS_TEXT, ChartFrame, EmptyVisual, chartSummary, formatAxis, formatDetail, niceMax, roleColumn, seriesColor, tr, useVisualMeta,
} from './chartPrimitives';
import {
  CategoryTicks, MUTED_OPACITY, PlotAxes, familyRole, isField, isNumber, markSelection, measureRole, planCategories, textOf,
} from './markPrimitives';

const paretoRoles = (visual: InterpretedVisual) => ({
  categoryRole: familyRole(visual, ['category', 'x_axis', 'row'], isField),
  valueRole: measureRole(visual, ['value', 'y_axis', 'y']),
});

export const ParetoVisual = withRowTotals((props: VisualProps) => <ParetoPlot {...props} />, (visual) => {
  const { categoryRole, valueRole } = paretoRoles(visual);
  return { area: true, keys: [categoryRole], values: [valueRole] };
});

const ParetoPlot: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale, width, height } = frame;

  const { categoryRole, valueRole } = paretoRoles(visual);
  const labels = roleColumn(categoryRole);
  const totals = new Map<string, { label: string; row: number; value: number }>();
  for (const [row, value] of roleColumn(valueRole).entries()) {
    if (!isNumber(value)) {continue;}
    const label = textOf(labels[row]);
    const entry = totals.get(label) ?? { label, row, value: 0 };
    entry.value += value;
    totals.set(label, entry);
  }
  const entries = [...totals.values()].filter((entry) => entry.value > 0).sort((a, b) => b.value - a.value);
  if (entries.length === 0) {
    return <EmptyVisual className="dv-pareto" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }

  const total = entries.reduce((sum, entry) => sum + entry.value, 0);
  let running = 0;
  const cumulative = entries.map((entry) => {
    running += entry.value;
    return running / total;
  });
  const valueRef = valueRole?.ref ?? '';
  const format = roleFormat(visual, valueRef);
  const max = niceMax(entries[0].value);
  const fontSize = Math.max(7, 10 * typeScale);
  const smallSize = Math.max(7, 9.5 * typeScale);
  const left = Math.min(Math.max(38, formatAxis(max, valueRef, format).length * 6.2 + 16), width * 0.3);
  const right = 38;
  const top = 16;
  const axis = planCategories(entries.map((entry) => entry.label), width - left - right, height, fontSize);
  const baseline = height - axis.height;
  const band = (width - left - right) / entries.length;
  const barWidth = Math.max(1, Math.min(56, band * 0.72));
  const xAt = (index: number) => left + (index + 0.5) * band;
  const yBar = (value: number) => baseline - (value / max) * (baseline - top);
  const yShare = (share: number) => yBar(share * max);
  const tickCount = Math.max(2, Math.min(5, Math.floor((baseline - top) / 30)));
  const lineColor = seriesColor(1);
  const selection = markSelection(props);

  return (
    <ChartFrame
      className="dv-pareto"
      desc={chartSummary('pareto', valueRef, entries.length, formatScalar(total, valueRef, format))}
      height={height}
      ref={frame.ref}
      sectionProps={{ 'data-pareto-categories': entries.length }}
      sid={sid}
      title={title}
      typeScale={typeScale}
      width={width}
    >
      <PlotAxes bottom={baseline} fontSize={fontSize} left={left} right={width - right} top={top}
        y={{ at: yBar, format: (tick) => formatAxis(tick, valueRef, format), ticks: Array.from({ length: tickCount }, (_, index) => (max * index) / (tickCount - 1)) }} />
      {[0, 0.25, 0.5, 0.75, 1].map((tick) => (
        <text fill={AXIS_TEXT} fontSize={smallSize} key={tick} x={width - right + 6} y={yShare(tick) + 3.5}>{`${tick * 100}%`}</text>
      ))}
      <line data-pareto-guide="80" stroke={AXIS_TEXT} strokeDasharray="4 3" x1={left} x2={width - right} y1={yShare(0.8)} y2={yShare(0.8)}>
        <title>80%</title>
      </line>
      {entries.map((entry, index) => (
        <rect
          className="dv-bar"
          fill={ACCENT_COLOR}
          fillOpacity={selection.muted(entry.row) ? MUTED_OPACITY : undefined}
          height={Math.max(1, baseline - yBar(entry.value))}
          key={entry.label}
          rx="1.5"
          width={barWidth}
          x={xAt(index) - barWidth / 2}
          y={yBar(entry.value)}
          {...selection.attrs(categoryRole, entry.row, entry.label)}
        >
          <title>{`${entry.label}: ${formatDetail(entry.value, valueRef, format)} · ${Math.round(cumulative[index] * 100)}% ${tr('acumulado', 'cumulative')}`}</title>
        </rect>
      ))}
      <CategoryTicks categories={axis} fontSize={fontSize} xAt={xAt} y={baseline} />
      <polyline className="dv-pareto-line" data-pareto-cumulative="true" fill="none" points={cumulative.map((share, index) => `${xAt(index)},${yShare(share)}`).join(' ')} pointerEvents="none" stroke={lineColor} strokeLinejoin="round" strokeWidth="2">
        <title>{`${formatScalar(total, valueRef, format)} total · ${tr('línea de % acumulado', 'cumulative % line')}`}</title>
      </polyline>
      {band >= 6 && cumulative.map((share, index) => (
        <circle cx={xAt(index)} cy={yShare(share)} fill={lineColor} key={index} pointerEvents="none" r="2.5" />
      ))}
    </ChartFrame>
  );
};
