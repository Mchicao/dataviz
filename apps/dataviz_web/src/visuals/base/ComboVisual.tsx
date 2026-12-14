import React from 'react';
import type { VisualProps } from './types';
import { getRole } from './data';
import { planAxisDensity, truncateLabel } from './axisDensity';
import {
  ACCENT_COLOR,
  AXIS_TEXT,
  ChartFrame,
  EmptyVisual,
  GRID_COLOR,
  formatAxis,
  formatDetail,
  minOf,
  niceMax,
  numericOf,
  roleColumn,
  seriesColor,
  useVisualMeta,
} from './chartPrimitives';

export const ComboVisual: React.FC<VisualProps> = ({ visual }) => {
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale } = frame;

  const categoryRole = getRole(visual, ['category', 'x_axis']);
  const barRole = getRole(visual, ['value', 'y_axis', 'y']);
  const lineRole = getRole(visual, ['comparison_metric', 'comparison', 'value_2', 'y_axis_2']);
  const labels = roleColumn(categoryRole);
  const barValues = roleColumn(barRole).map(numericOf);
  const lineValues = lineRole && lineRole.ref !== barRole?.ref ? roleColumn(lineRole).map(numericOf) : [];

  const n = Math.max(labels.length, barValues.length, lineValues.length);
  if (n === 0 || barValues.length === 0) {
    return <EmptyVisual className="dv-combo" reason="no data" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }

  const barRef = barRole?.ref ?? '';
  const lineRef = lineRole?.ref ?? '';
  const format = visual.format_string;
  const maxBar = niceMax(Math.max(...barValues, 0));
  const maxLine = niceMax(Math.max(...lineValues, 0));
  const minShare = Math.min(minOf(barValues, 0) / maxBar, minOf(lineValues, 0) / maxLine, 0);
  const minus = minShare < 0 ? 1 : 0;
  const left = Math.min(Math.max(38, (formatAxis(maxBar, barRef, format).length + minus) * 6.2 + 16), frame.width * 0.26);
  const right = Math.max(30, (formatAxis(maxLine, lineRef).length + minus) * 6.2 + 12);
  const top = 16;
  const bottom = 34;
  const innerWidth = frame.width - left - right;
  const innerHeight = frame.height - top - bottom;
  const tickCount = Math.max(2, Math.min(5, Math.floor(innerHeight / 30)));
  const negativeTicks = minShare < 0 ? Math.max(1, Math.floor(-minShare * (tickCount - 1) + 1e-6)) : 0;
  const shares = [
    ...Array.from({ length: negativeTicks }, (_, i) => (minShare * (negativeTicks - i)) / negativeTicks),
    ...Array.from({ length: tickCount }, (_, i) => i / (tickCount - 1)),
  ];
  const room = negativeTicks ? Math.min(14, innerHeight / 3) : 0;
  const floor = frame.height - bottom;
  const yAt = (share: number) => floor - room - ((share - minShare) / (1 - minShare)) * (innerHeight - room);
  const yBar = (value: number) => yAt(value / maxBar);
  const yLine = (value: number) => yAt(value / maxLine);
  const baseline = yAt(0);
  const barWidth = Math.max(4, Math.min(52, (innerWidth / n) * 0.62));
  const xAt = (index: number) => left + ((index + 0.5) / n) * innerWidth;
  const axisPlan = planAxisDensity(labels.map((l) => String(l ?? '')), innerWidth, Math.max(0, Math.min(52, innerHeight * 0.2)));
  const linePath = lineValues.map((value, i) => `${xAt(i)},${yLine(value)}`).join(' ');
  const lineColor = seriesColor(1);
  const legend = [
    { color: ACCENT_COLOR, name: barRef.replace(/^(measure|field):/, '') },
    ...(lineValues.length > 0 ? [{ color: lineColor, name: lineRef.replace(/^(measure|field):/, '') }] : []),
  ];
  const fontSz = Math.max(7, 10 * typeScale);
  const smallSz = Math.max(7, 9.5 * typeScale);
  const legendWidth = (frame.width - left) / legend.length;

  return (
    <ChartFrame
      className="dv-combo"
      desc={`combination chart of ${barRef} as columns and ${lineRef || 'secondary measure'} as a line, ${n} categories, dual y axes.`}
      height={frame.height}
      ref={frame.ref}
      sectionProps={{ 'data-combo-categories': n }}
      sid={sid}
      title={title}
      typeScale={typeScale}
      width={frame.width}
    >
      {shares.map((share) => {
        const y = yAt(share);
        return (
          <g key={share}>
            <line x1={left} y1={y} x2={frame.width - right} y2={y} stroke={GRID_COLOR} strokeDasharray={share === 0 ? undefined : '3 3'} />
            <text x={left - 6} y={y + 3.5} textAnchor="end" fill={AXIS_TEXT} fontSize={fontSz}>
              {formatAxis(share * maxBar, barRef, format)}
            </text>
            {lineValues.length > 0 && (
              <text x={frame.width - right + 6} y={y + 3.5} fill={lineColor} fontSize={smallSz}>
                {formatAxis(share * maxLine, lineRef)}
              </text>
            )}
          </g>
        );
      })}
      {barValues.map((value, index) => {
        const lbl = String(labels[index] ?? '');
        const y = yBar(value);
        return (
          <g key={index}>
            <rect
              className="dv-bar"
              fill={ACCENT_COLOR}
              height={Math.max(1, Math.abs(y - baseline))}
              rx="1.5"
              width={barWidth}
              x={xAt(index) - barWidth / 2}
              y={Math.min(y, baseline)}
            >
              <title>{`${String(labels[index] ?? index)} · ${barRef}: ${formatDetail(value, barRef, format)}${lineValues.length > 0 ? ` · ${lineRef}: ${formatAxis(lineValues[index] ?? 0, lineRef)}` : ''}`}</title>
            </rect>
            {index % axisPlan.stride === 0 && (
              <text textAnchor="middle" x={xAt(index)} y={floor + 14} fill={AXIS_TEXT} fontSize={fontSz}>
                <title>{lbl}</title>
                {truncateLabel(lbl, axisPlan.mode === 'rotated' ? 14 : axisPlan.maxChars)}
              </text>
            )}
          </g>
        );
      })}
      {lineValues.length > 0 && (
        <g data-combo-line="true">
          <polyline fill="none" points={linePath} stroke={lineColor} strokeWidth="2" strokeLinejoin="round" strokeLinecap="round" />
          {lineValues.map((value, index) => (
            <circle cx={xAt(index)} cy={yLine(value)} fill={lineColor} key={index} r="3" />
          ))}
        </g>
      )}
      <line x1={left} y1={baseline} x2={frame.width - right} y2={baseline} stroke="var(--dv-axis-line, #b9c2cb)" />
      <g aria-label="Series legend">
        {legend.map((entry, index) => (
          <g key={entry.name}>
            <rect fill={entry.color} height="9" rx="2" width="9" x={left + index * legendWidth} y={frame.height - 14} />
            <text fill={AXIS_TEXT} fontSize={smallSz} x={left + index * legendWidth + 14} y={frame.height - 6}>
              <title>{entry.name}</title>
              {truncateLabel(entry.name, Math.max(1, Math.floor((legendWidth - 20) / (0.6 * smallSz))))}
            </text>
          </g>
        ))}
      </g>
    </ChartFrame>
  );
};

