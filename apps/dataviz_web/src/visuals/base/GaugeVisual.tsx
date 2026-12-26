import React from 'react';
import type { InterpretedRole } from '../../runtime/types';
import type { VisualProps } from './types';
import { formatScalar, roleFormat } from './data';
import {
  ACCENT_COLOR, AXIS_TEXT, ChartFrame, EmptyVisual, GRID_COLOR, formatAxis, formatDetail, niceMax, roleColumn, roleLabel, tr, useVisualMeta,
} from './chartPrimitives';
import { familyRole, isNumber, measureRole } from './markPrimitives';

const totalOf = (role: InterpretedRole | undefined): number | null => {
  const numbers = roleColumn(role).filter(isNumber);
  return numbers.length > 0 ? numbers.reduce((sum, value) => sum + value, 0) : null;
};

export const GaugeVisual: React.FC<VisualProps> = ({ visual }) => {
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale, width, height } = frame;

  const valueRole = measureRole(visual, ['value', 'y_axis', 'y']);
  const value = totalOf(valueRole);
  if (value === null) {
    return <EmptyVisual className="dv-gauge" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }
  const target = totalOf(familyRole(visual, ['target_metric', 'target', 'comparison_metric']));
  const valueRef = valueRole?.ref ?? '';
  const format = roleFormat(visual, valueRef);
  const low = totalOf(familyRole(visual, ['min'])) ?? Math.min(0, -niceMax(-Math.min(value, target ?? 0, 0)) * (Math.min(value, target ?? 0) < 0 ? 1 : 0));
  const top = totalOf(familyRole(visual, ['max'])) ?? niceMax(Math.max(value, target ?? 0) * 1.08);
  const high = top > low ? top : low + 1;
  const shareOf = (amount: number) => Math.min(1, Math.max(0, (amount - low) / (high - low)));
  const fontSize = Math.max(8, 10 * typeScale);
  const cx = width / 2;
  const cy = height - fontSize - 10;
  const radius = Math.max(16, Math.min(width / 2 - 24, cy - 12) * 0.92);
  const thickness = Math.max(8, radius * 0.18);
  const pointAt = (share: number, reach = radius) => {
    const angle = Math.PI * (1 - share);
    return { x: cx + reach * Math.cos(angle), y: cy - reach * Math.sin(angle) };
  };
  const start = pointAt(0);
  const end = pointAt(shareOf(value));
  const mark = target === null ? null : [pointAt(shareOf(target), radius - thickness * 0.75), pointAt(shareOf(target), radius + thickness * 0.75)];
  const reached = target !== null && target > 0 && value >= target;
  const targetText = target === null ? '' : `${tr('objetivo', 'target')} ${formatAxis(target, valueRef, format)}${target > 0 ? ` · ${Math.round((value / target) * 100)}%` : ''}`;
  const shown = formatAxis(value, valueRef, format);
  const room = (radius - thickness) * 1.7;

  return (
    <ChartFrame
      className="dv-gauge"
      desc={`${tr('indicador', 'gauge')}: ${roleLabel(visual, valueRef)}, ${formatScalar(value, valueRef, format)} / ${formatScalar(high, valueRef, format)}${target === null ? '' : `, ${tr('objetivo', 'target')} ${formatScalar(target, valueRef, format)}`}`}
      height={height}
      ref={frame.ref}
      sectionProps={{ 'data-gauge-ceiling': high, 'data-gauge-floor': low, ...(target === null ? {} : { 'data-gauge-target': target }), 'data-gauge-value': value }}
      sid={sid}
      title={title}
      typeScale={typeScale}
      width={width}
    >
      <path d={`M${start.x},${start.y} A${radius},${radius} 0 0 1 ${cx + radius},${cy}`} fill="none" stroke={GRID_COLOR} strokeWidth={thickness} />
      <path className="dv-gauge-arc" d={`M${start.x},${start.y} A${radius},${radius} 0 0 1 ${end.x},${end.y}`} fill="none" stroke={reached ? '#59a14f' : ACCENT_COLOR} strokeWidth={thickness}>
        <title>{`${formatDetail(value, valueRef, format)} ${tr('de', 'of')} ${formatDetail(high, valueRef, format)}${target === null ? '' : ` · ${tr('objetivo', 'target')} ${formatDetail(target, valueRef, format)}`}`}</title>
      </path>
      {mark && (
        <line className="dv-gauge-target" data-gauge-target-mark="true" stroke="var(--dv-text, #172536)" strokeWidth={Math.max(2, radius * 0.03)} x1={mark[0].x} x2={mark[1].x} y1={mark[0].y} y2={mark[1].y} />
      )}
      <text fill="var(--dv-text, #172536)" fontSize={Math.max(10, Math.min(radius * 0.34, room / (shown.length * 0.58)))} fontWeight="600" textAnchor="middle" x={cx} y={cy - radius * (target === null ? 0.12 : 0.24)}>{shown}</text>
      {target !== null && (
        <text fill={AXIS_TEXT} fontSize={Math.max(7, Math.min(radius * 0.15, room / (targetText.length * 0.55)))} textAnchor="middle" x={cx} y={cy - radius * 0.04}>{targetText}</text>
      )}
      <text fill={AXIS_TEXT} fontSize={fontSize} textAnchor="middle" x={cx - radius} y={cy + fontSize + 3}>{formatAxis(low, valueRef, format)}</text>
      <text fill={AXIS_TEXT} fontSize={fontSize} textAnchor="middle" x={cx + radius} y={cy + fontSize + 3}>{formatAxis(high, valueRef, format)}</text>
    </ChartFrame>
  );
};
