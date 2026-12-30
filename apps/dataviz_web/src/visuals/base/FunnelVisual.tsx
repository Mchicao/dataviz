import React from 'react';
import type { InterpretedVisual } from '../../runtime/types';
import type { VisualProps } from './types';
import { withRowTotals } from './RowTotals';
import { formatScalar, getRole, roleFormat } from './data';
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
  roleLabel,
  useVisualMeta,
  chartSummary,
  tr,
} from './chartPrimitives';
import { MUTED_OPACITY, markSelection } from './markPrimitives';

interface Stage {
  label: string;
  row: number;
  value: number;
}

const funnelRoles = (visual: InterpretedVisual) => ({
  categoryRole: getRole(visual, ['category', 'stage', 'x_axis']),
  valueRole: getRole(visual, ['value', 'y_axis', 'y', 'size']),
});

export const FunnelVisual = withRowTotals((props: VisualProps) => <FunnelPlot {...props} />, (visual) => {
  const { categoryRole, valueRole } = funnelRoles(visual);
  return { area: true, keys: [categoryRole], values: categoryRole?.ref.startsWith('field:') ? [valueRole] : [] };
});

const FunnelPlot: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const frame = useVisualMeta(visual);
  const { sid, title, typeScale } = frame;

  const { categoryRole, valueRole } = funnelRoles(visual);
  const labels = roleColumn(categoryRole);
  const values = roleColumn(valueRole);
  const roles = Object.values(visual.roles);
  const stages: Stage[] = (roles.every(({ ref }) => ref.startsWith('measure:'))
    ? roles.map((role) => ({ label: roleLabel(visual, role.ref), row: -1, value: numericOf(roleColumn(role)[0] ?? 0) }))
    : labels.map((label, row) => ({ label: String(label ?? row), row, value: numericOf(values[row] ?? 0) })))
    .filter((stage) => stage.value > 0)
    .sort((a, b) => b.value - a.value);

  if (stages.length === 0) {
    return <EmptyVisual className="dv-funnel" ref={frame.ref} sid={sid} title={title} typeScale={typeScale} />;
  }

  const max = stages[0]?.value ?? 1;
  const top = 14;
  const bottom = 26;
  const named = visual.properties?.show_category_labels !== false;
  const longest = Math.max(...stages.map((s) => s.label.length), 4);
  const left = named ? Math.min(Math.max(48, Math.min(longest, 16) * 6.4 + 12), frame.width * 0.32) : 12;
  const right = 12;
  const funnelMaxHalf = (frame.width - left - right) / 2;
  const funnelCenter = left + funnelMaxHalf;
  const band = (frame.height - top - bottom) / stages.length;
  const format = roleFormat(visual, valueRole?.ref);
  const valueRef = valueRole?.ref ?? '';
  const fontSz = Math.max(7, 10 * typeScale);
  const selection = markSelection(props);

  return (
    <ChartFrame
      className="dv-funnel"
      desc={chartSummary(tr('embudo', 'funnel'), valueRef, stages.length, `${formatScalar(stages[0]?.value ?? 0, valueRef, format)} – ${formatScalar(stages.at(-1)?.value ?? 0, valueRef, format)}`)}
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
        const muted = stage.row >= 0 && selection.muted(stage.row);
        return (
          <polygon
            className="dv-funnel-stage"
            data-funnel-stage={stage.label}
            fill={ACCENT_COLOR}
            fillOpacity={muted ? MUTED_OPACITY : 0.8 + 0.2 * share}
            key={`${stage.label}-${stage.row}`}
            points={`${funnelCenter - halfTop},${yTop} ${funnelCenter + halfTop},${yTop} ${funnelCenter + halfBottom},${yBottom} ${funnelCenter - halfBottom},${yBottom}`}
            rx="2"
            {...(stage.row >= 0 ? selection.attrs(categoryRole, stage.row, stage.label) : {})}
          >
            <title>{`${stage.label}: ${formatDetail(stage.value, valueRef, format)} (${Math.round(share * 100)}% ${tr('de', 'of')} ${formatScalar(max, valueRef, format)})`}</title>
          </polygon>
        );
      })}
      {stages.map((stage, index) => {
        const yMid = top + index * band + band / 2 + 3.5;
        const share = stage.value / max;
        const text = `${formatAxis(stage.value, valueRef, format)} · ${Math.round(share * 100)}%`;
        const half = ((share + (stages[index + 1]?.value ?? 0) / max) / 2) * funnelMaxHalf;
        const inside = text.length * fontSz * 0.58 + 8 < half * 2;
        return (
          <g key={`label-${stage.label}`}>
            {named && <text x={left - 8} y={yMid} textAnchor="end" fill={AXIS_TEXT} fontSize={fontSz}>
              <title>{stage.label}</title>
              {truncateLabel(stage.label, 16)}
            </text>}
            <text x={inside ? funnelCenter : funnelCenter + share * funnelMaxHalf + 6} y={yMid} textAnchor={inside ? 'middle' : 'start'} fill={inside ? '#ffffff' : AXIS_TEXT} fontSize={fontSz} fontWeight={inside ? 600 : undefined} pointerEvents="none">
              {text}
            </text>
          </g>
        );
      })}
    </ChartFrame>
  );
};

