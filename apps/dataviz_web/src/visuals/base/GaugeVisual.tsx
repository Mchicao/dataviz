import React from 'react';
import type { VisualProps } from './types';
import { formatScalar, getRole } from './data';
import {
  ACCENT_COLOR,
  AXIS_TEXT,
  ChartFrame,
  EmptyVisual,
  GRID_COLOR,
  formatAxis,
  formatDetail,
  niceMax,
  numericOf,
  roleColumn,
  useVisualMeta,
} from './chartPrimitives';

export const GaugeVisual: React.FC<VisualProps> = ({ visual }) => {
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale } = frame;

  const valueRole = getRole(visual, ['value', 'y_axis', 'y']);
  const targetRole = getRole(visual, ['target_metric', 'target', 'comparison_metric']);
  const valueColumn = roleColumn(valueRole);
  const value = valueColumn.reduce<number>((sum, cell) => sum + numericOf(cell), 0);
  const target = roleColumn(targetRole).reduce<number>((sum, cell) => sum + numericOf(cell), 0);

  if (valueColumn.length === 0 || !Number.isFinite(value)) {
    return <EmptyVisual className="dv-gauge" reason="no data" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }

  const format = visual.format_string;
  const valueRef = valueRole?.ref ?? '';
  const ceiling = niceMax(Math.max(value, Math.max(target, 0)) * 1.08);
  const ratio = Math.min(1, Math.max(0, value / ceiling));
  const cx = frame.width / 2;
  const cy = frame.height * 0.86;
  const radius = Math.min(frame.width / 2 - 24, frame.height * 0.72);
  const pointAt = (share: number) => {
    const angle = Math.PI * (1 - share);
    return { x: cx + radius * Math.cos(angle), y: cy - radius * Math.sin(angle) };
  };
  const start = pointAt(0);
  const valuePoint = pointAt(ratio);
  const targetPoint = target > 0 ? pointAt(Math.min(1, target / ceiling)) : null;
  const strokeW = Math.max(10, radius * 0.16);

  return (
    <ChartFrame
      className="dv-gauge"
      desc={`gauge of ${valueRef}: ${formatScalar(value, valueRef, format)} of ${formatScalar(ceiling, valueRef, format)}${target > 0 ? `, target ${formatScalar(target, valueRef, format)}` : ''}.`}
      height={frame.height}
      ref={frame.ref}
      sectionProps={{
        'data-gauge-ceiling': ceiling,
        'data-gauge-target': target,
        'data-gauge-value': value,
      }}
      sid={sid}
      title={title}
      typeScale={typeScale}
      width={frame.width}
    >
      <path
        d={`M${start.x},${start.y} A${radius},${radius} 0 0 1 ${cx + radius},${cy}`}
        fill="none"
        stroke={GRID_COLOR}
        strokeWidth={strokeW}
        strokeLinecap="round"
      />
      <path
        className="dv-gauge-arc"
        d={`M${start.x},${start.y} A${radius},${radius} 0 ${ratio > 0.5 ? 1 : 0} 1 ${valuePoint.x},${valuePoint.y}`}
        fill="none"
        stroke={target > 0 && value >= target ? '#59a14f' : ACCENT_COLOR}
        strokeWidth={strokeW}
        strokeLinecap="round"
      >
        <title>{`${formatDetail(value, valueRef, format)} of ${formatDetail(ceiling, valueRef, format)}${target > 0 ? ` · objetivo ${formatDetail(target, valueRef, format)}` : ''}`}</title>
      </path>
      {targetPoint && (
        <g className="dv-gauge-target" data-gauge-target-mark="true">
          <line
            stroke="var(--dv-axis-text, #37474f)"
            strokeLinecap="round"
            strokeWidth={Math.max(2, radius * 0.035)}
            x1={targetPoint.x}
            x2={targetPoint.x}
            y1={targetPoint.y - radius * 0.12}
            y2={targetPoint.y + radius * 0.12}
          />
        </g>
      )}
      <text textAnchor="middle" x={cx} y={cy - radius * 0.28} fill="var(--dv-text, #172536)" fontSize={Math.max(14, radius * 0.34)} fontWeight="600">
        {formatAxis(value, valueRef, format)}
      </text>
      {target > 0 && (
        <text textAnchor="middle" x={cx} y={cy - radius * 0.06} fill={AXIS_TEXT} fontSize={Math.max(9, radius * 0.15)}>
          {`objetivo ${formatAxis(target, valueRef, format)} · ${Math.round((value / target) * 100)}%`}
        </text>
      )}
    </ChartFrame>
  );
};

