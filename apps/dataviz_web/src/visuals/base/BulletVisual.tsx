import React from 'react';
import type { VisualProps } from './types';
import { memberColor } from './visualLook';
import { formatScalar, roleFormat } from './data';
import {
  ACCENT_COLOR, AXIS_TEXT, ChartFrame, EmptyVisual, chartSummary, formatAxis, formatDetail, maxOf, minOf, roleColumn, tr, useVisualMeta,
} from './chartPrimitives';
import {
  MUTED_OPACITY, PlotAxes, RowTicks, familyRole, familyRoles, isField, isMeasure, isNumber, labelGutter, markSelection, measureRole, rangeScale, textOf,
} from './markPrimitives';

interface BulletRow {
  label: string;
  row: number;
  target: number | null;
  value: number;
}

const BANDS = [
  { fill: '#e4eaf1', share: 1 },
  { fill: '#cfd9e4', share: 0.8 },
  { fill: '#b7c5d4', share: 0.6 },
];

export const BulletVisual: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale, width, height } = frame;

  const categoryRole = familyRole(visual, ['category', 'row', 'y_axis', 'x_axis', 'series'], isField);
  const targetName = familyRole(visual, ['comparison_metric', 'target_metric', 'target']);
  const measures = familyRoles(visual, ['value', 'y_axis', 'x_axis'], (role) => isMeasure(role) && role.ref !== targetName?.ref);
  const valueRole = measures[0] ?? measureRole(visual, ['value']);
  const labels = roleColumn(categoryRole);
  const colors = roleColumn(visual.roles.color);
  const values = roleColumn(valueRole);
  const targets = roleColumn(targetName ?? measures[1]);
  const groups = new Map<string, BulletRow>();
  for (const [row, value] of values.entries()) {
    if (!isNumber(value)) {continue;}
    const label = categoryRole ? textOf(labels[row]) : 'Total';
    const target = targets[row];
    const group = groups.get(label) ?? { label, row, target: null, value: 0 };
    group.value += value;
    group.target ??= isNumber(target) ? target : null;
    groups.set(label, group);
  }
  const rows = [...groups.values()];
  if (rows.length === 0) {
    return <EmptyVisual className="dv-bullet" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }

  const valueRef = valueRole?.ref ?? '';
  const format = roleFormat(visual, valueRef);
  const fontSize = Math.max(7, 10 * typeScale);
  const labelSize = Math.max(7, 9.5 * typeScale);
  const top = 10;
  const bottom = height - fontSize - 12;
  const left = categoryRole ? Math.min(Math.max(48, labelGutter(rows.map((row) => row.label), fontSize)), width * 0.32) : 16;
  const valueTexts = rows.map((row) => formatAxis(row.value, valueRef, format));
  const right = maxOf(valueTexts.map((text) => text.length)) * labelSize * 0.58 + 14;
  const ends = rows.flatMap((row) => [row.value, row.target ?? 0]);
  const scale = rangeScale(minOf(ends, 0), maxOf(ends, 0), Math.max(2, Math.min(6, Math.floor((width - left - right) / 70))));
  const xAt = (value: number) => left + ((value - scale.min) / (scale.max - scale.min)) * (width - left - right);
  const band = (bottom - top) / rows.length;
  const barHeight = Math.max(3, Math.min(34, band * 0.6));
  const selection = markSelection(props);

  return (
    <ChartFrame
      className="dv-bullet"
      desc={chartSummary('bullet', valueRef, rows.length, `${formatScalar(scale.min, valueRef, format)} – ${formatScalar(scale.max, valueRef, format)}`)}
      height={height}
      ref={frame.ref}
      sectionProps={{ 'data-bullet-rows': rows.length }}
      sid={sid}
      title={title}
      typeScale={typeScale}
      width={width}
    >
      <PlotAxes bottom={bottom} fontSize={fontSize} left={left} right={width - right} top={top}
        x={{ at: xAt, format: (tick) => formatAxis(tick, valueRef, format), ticks: scale.ticks }}
        y={{ at: () => bottom, format: () => '', ticks: [] }} />
      {categoryRole && <RowTicks band={band} fontSize={fontSize} names={rows.map((row) => row.label)} top={top} x={left - 8} />}
      {rows.map((row, index) => {
        const y = top + index * band + (band - barHeight) / 2;
        const { target } = row;
        const onTarget = target !== null && row.value >= target;
        return (
          <g data-bullet-row={row.label} key={row.label}>
            {target !== null && target > 0 && BANDS.map((zone) => (
              <rect data-bullet-band={zone.share} fill={zone.fill} height={barHeight} key={zone.share} width={xAt(target * zone.share) - xAt(0)} x={xAt(0)} y={y} />
            ))}
            <rect
              className="dv-bullet-bar"
              data-bullet-on-target={onTarget ? 'true' : 'false'}
              fill={memberColor(visual.look, colors[row.row]) ?? (onTarget ? '#59a14f' : ACCENT_COLOR)}
              fillOpacity={selection.muted(row.row) ? MUTED_OPACITY : undefined}
              height={barHeight * 0.46}
              width={Math.max(1, Math.abs(xAt(row.value) - xAt(0)))}
              x={Math.min(xAt(row.value), xAt(0))}
              y={y + barHeight * 0.27}
              {...selection.attrs(categoryRole, row.row, row.label)}
            >
              <title>{`${row.label}: ${formatDetail(row.value, valueRef, format)}${target === null ? '' : ` ${tr('de objetivo', 'of target')} ${formatDetail(target, valueRef, format)}${target > 0 ? ` (${Math.round((row.value / target) * 100)}%)` : ''}`}`}</title>
            </rect>
            {target !== null && (
              <line className="dv-bullet-target" data-bullet-target={row.label} stroke="var(--dv-text, #172536)" strokeWidth="2.5" x1={xAt(target)} x2={xAt(target)} y1={y - 1} y2={y + barHeight + 1} />
            )}
            {band >= labelSize && (
              <text fill={AXIS_TEXT} fontSize={labelSize} x={xAt(Math.max(row.value, target ?? 0, 0)) + 6} y={y + barHeight / 2 + labelSize * 0.35}>{valueTexts[index]}</text>
            )}
          </g>
        );
      })}
    </ChartFrame>
  );
};
