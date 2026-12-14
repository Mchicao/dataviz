import React from 'react';
import type { VisualProps } from './types';
import { formatScalar, getRole } from './data';
import { truncateLabel } from './axisDensity';
import {
  ACCENT_COLOR,
  AXIS_TEXT,
  ChartFrame,
  EmptyVisual,
  formatAxis,
  formatDetail,
  numericOf,
  roleColumn,
  useVisualMeta,
} from './chartPrimitives';

interface Stage {
  label: string;
  value: number;
}

export const FunnelVisual: React.FC<VisualProps> = ({ visual }) => {
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale } = frame;

  const categoryRole = getRole(visual, ['category', 'stage', 'x_axis']);
  const valueRole = getRole(visual, ['value', 'y_axis', 'y', 'size']);
  const labels = roleColumn(categoryRole);
  const values = roleColumn(valueRole);
  const stages: Stage[] = labels
    .map((label, index) => ({ label: String(label ?? index), value: numericOf(values[index] ?? 0) }))
    .filter((stage) => stage.value > 0)
    .sort((a, b) => b.value - a.value);

  if (stages.length === 0) {
    return <EmptyVisual className="dv-funnel" reason="no data" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }

  const max = stages[0]?.value ?? 1;
  const top = 14;
  const bottom = 26;
  const longest = Math.max(...stages.map((s) => s.label.length), 4);
  const left = Math.min(Math.max(48, Math.min(longest, 16) * 6.4 + 12), frame.width * 0.32);
  const right = 12;
  const funnelMaxHalf = (frame.width - left - right) / 2;
  const funnelCenter = left + funnelMaxHalf;
  const band = (frame.height - top - bottom) / stages.length;
  const format = visual.format_string;
  const valueRef = valueRole?.ref ?? '';
  const fontSz = Math.max(7, 10 * typeScale);

  return (
    <ChartFrame
      className="dv-funnel"
      desc={`funnel of ${valueRef} across ${stages.length} stages, from ${formatScalar(stages[0]?.value ?? 0, valueRef, format)} down to ${formatScalar(stages.at(-1)?.value ?? 0, valueRef, format)}.`}
      height={frame.height}
      ref={frame.ref}
      sectionProps={{ 'data-funnel-stages': stages.length }}
      sid={sid}
      title={title}
      typeScale={typeScale}
      width={frame.width}
    >
      {stages.map((stage, index) => {
        const yTop = top + index * band;
        const yBottom = yTop + band;
        const nextValue = stages[index + 1]?.value ?? 0;
        const halfTop = (stage.value / max) * funnelMaxHalf;
        const halfBottom = (Math.max(nextValue, 0) / max) * funnelMaxHalf;
        const share = stage.value / max;
        return (
          <polygon
            className="dv-funnel-stage"
            data-funnel-stage={stage.label}
            fill={ACCENT_COLOR}
            fillOpacity={0.55 + 0.45 * share}
            key={stage.label}
            points={`${funnelCenter - halfTop},${yTop} ${funnelCenter + halfTop},${yTop} ${funnelCenter + halfBottom},${yBottom} ${funnelCenter - halfBottom},${yBottom}`}
            rx="2"
          >
            <title>{`${stage.label}: ${formatDetail(stage.value, valueRef, format)} (${Math.round(share * 100)}% of ${formatScalar(max, valueRef, format)})`}</title>
          </polygon>
        );
      })}
      {stages.map((stage, index) => {
        const yMid = top + index * band + band / 2 + 3.5;
        const share = max > 0 ? stage.value / max : 0;
        return (
          <g key={`label-${stage.label}`}>
            <text x={left - 8} y={yMid} textAnchor="end" fill={AXIS_TEXT} fontSize={fontSz}>
              <title>{stage.label}</title>
              {truncateLabel(stage.label, 16)}
            </text>
            <text x={frame.width - right} y={yMid} textAnchor="end" fill={AXIS_TEXT} fontSize={fontSz}>
              {`${formatAxis(stage.value, valueRef, format)} · ${Math.round(share * 100)}%`}
            </text>
          </g>
        );
      })}
    </ChartFrame>
  );
};

